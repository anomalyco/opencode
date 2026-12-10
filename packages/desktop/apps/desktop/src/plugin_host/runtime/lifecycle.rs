//! Plugin runtime lifecycle: stepping `Life`, `Trust`, and `Hot`, starting/stopping/reloading
//! PsychoScript VMs, delivering host signals, and the per-frame `poll` loop.

use rune::Tx;
use rune_psychoscript::bridge::{HostCtx, Val};
use rune_psychoscript::{Data, ErrorKind, JsVal, LogLevel, Script};

use super::boot::save_record;
use super::{app_half, dormant, hot, plugin, sources, vm};
use crate::App;
use crate::plugin_host::{
    FlyoutEvent, Hot, HotEffect, Life, LifeEffect, LifeEvent, Origin, Overlay, Trust, TrustEffect, TrustEvent,
    bump, console, cx, epoch, mark, project_request, requests, server_sources, servers, services, stores, tasks,
};
use crate::shell::perf::spans;

/// Steps plugin `i`'s life with `event` and carries out what the step asks for.
pub fn drive(app: &mut App, i: usize, event: LifeEvent) {
    let sleeping = matches!(event, LifeEvent::Sleep);
    let start_failed = matches!(event, LifeEvent::StartFailed(_, _));
    let life = std::mem::replace(&mut app.plugins.list[i].life, Life::Discovered);
    let (life, effects) = life.step(event);
    app.plugins.list[i].life = life;
    if start_failed {
        let id = app.plugins.list[i].manifest.id.clone();
        app.plugins.clear_model_badges(&id, None);
    }
    for effect in effects {
        match effect {
            LifeEffect::Start => start(app, i),
            LifeEffect::Stop(script) => stop(app, i, script, sleeping),
            LifeEffect::Report(e) => console::push(&app.plugins.list[i].manifest.id, LogLevel::Error, &e),
        }
    }
    crate::plugin_host::contrib::bump();
    bump();
}

/// [`LifeEffect::Start`]: plugin `i`'s stores, catalogs, app half and window half; then
/// `Started` or `StartFailed`.
fn start(app: &mut App, i: usize) {
    // Its first read has its saved value: its values come into memory first.
    if !app.plugins.list[i].manifest.stores.is_empty() && !stores::answers_for(&app.plugins.list[i].manifest.id) {
        let id = app.plugins.list[i].manifest.id.clone();
        stores::load(app, vec![id.clone()], false, move |app, tx| {
            if let Some(i) = app.plugins.find(&id).filter(|&i| matches!(app.plugins.list[i].life, Life::Loading)) {
                start_loaded(app, i);
                rune::Tracked::touch(&app.plugins);
                tx.instant();
            }
        });
        return;
    }
    start_loaded(app, i);
}

/// Folder name passed to `Sources::folder` for stack traces (disk directory name or plugin id).
pub(super) fn plugin_folder(origin: &Origin, id: &str) -> String {
    origin.dir().and_then(|d| d.file_name()).map_or_else(|| id.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Compiles `sources`, reusing `prev` when present and decoding `.psbc` lazily for embedded plugins.
pub(super) fn compile_sources(
    sources: &rune_psychoscript::Sources,
    embedded: bool,
    prev: Option<&rune_psychoscript::Compiled>,
) -> Option<rune_psychoscript::Compiled> {
    match (embedded, prev) {
        (true, Some(p)) => sources.compile_lazy_from(p).ok(),
        (true, None) => sources.compile_lazy().ok(),
        (false, Some(p)) => sources.compile_from(p).ok(),
        (false, None) => sources.compile().ok(),
    }
}

/// The first piece of a dormant built-in's start in idle time (`dormant::poll`): its app half,
/// when it has one that doesn't run yet and its values are in memory. True when it started it.
pub(super) fn start_app_half(app: &mut App, id: &str) -> bool {
    let Some(i) = app.plugins.find(id) else { return false };
    let p = &app.plugins.list[i];
    let Some(entry) = p.manifest.app.clone() else { return false };
    if app_half::runs(id) || !stores::answers_for(id) {
        return false;
    }
    super::first_screen::migrate_pairing_keep_screen_active(app, id);
    let (manifest, origin, tier) = (p.manifest.clone(), p.origin.clone(), p.tier);
    let catalogs = origin.own_catalogs();
    let sources = origin.own_scripts(&plugin_folder(&origin, &manifest.id), &entry);
    let compiled = p.precompiled.clone().or_else(|| dormant::peek_precompiled(app, id, &origin)).and_then(|c| c.with_entry(&entry).ok());
    app_half::ensure(app, tier, &manifest, catalogs, &origin, sources, compiled);
    true
}

/// [`start`] once plugin `i`'s values are in memory.
fn start_loaded(app: &mut App, i: usize) {
    let id = app.plugins.list[i].manifest.id.clone();
    super::first_screen::migrate_pairing_keep_screen_active(app, &id);
    let precompiled = app.plugins.list[i].precompiled.take();
    let p = &app.plugins.list[i];
    let (manifest, origin, tier) = (p.manifest.clone(), p.origin.clone(), p.tier);
    let catalogs = origin.own_catalogs();
    *p.half.catalogs.borrow_mut() = catalogs.clone();
    sources::intern_origin_icons(&id, &origin);
    let folder = plugin_folder(&origin, &id);
    let sources = origin.own_scripts(&folder, &manifest.entry);
    // Reuse a precompiled bundle (from `boot::adopt` or `dormant` off-thread precompile) or the
    // running app half's bundle. Embedded plugins are already `.psbc`-validated at build time, so
    // synchronous fallback decodes lazily without eager unused-module work or worker-thread spawns.
    let compiled = precompiled.or_else(|| {
        let prev = app_half::compiled_for(&id, &origin);
        compile_sources(&sources, matches!(origin, Origin::Embedded { .. }), prev.as_ref())
    });
    if let Some(entry) = &manifest.app {
        let already_running = compiled
            .as_ref()
            .map_or_else(|| app_half::runs(&id), |c| app_half::upgrade_compiled(&id, &origin, c));
        if !already_running {
            let app_compiled = compiled.as_ref().and_then(|c| c.with_entry(entry).ok());
            let app_sources = if app_compiled.is_some() { sources.clone().entry(entry) } else { origin.own_scripts(&folder, entry) };
            app_half::ensure(app, tier, &manifest, catalogs, &origin, app_sources, app_compiled);
        }
    }
    let options = vm::options(app.plugins.list[i].half.clone());
    let script = cx::enter(app, || match compiled {
        Some(c) => Script::with_compiled(&id, sources, c, options),
        None => Script::with_options(&id, sources, options),
    });
    if let Some(w) = app.plugins.waker.clone() {
        script.set_waker(w);
    }
    let half = app.plugins.list[i].half.clone();
    let vm = script.vm_id();
    let adopted = half.adopt(vm);
    reap_vm_resources(app, &id, &half, vm);
    // Preserve `model_badges` / `go_usage` across `LifeEvent::Sleep` wakes (cleared on disable/error/forget and reload).
    let timed_out = script.error().is_some_and(|e| e.kind == ErrorKind::Timeout);
    let event = match (script.error(), adopted) {
        (None, true) => LifeEvent::Started(script),
        (error, _) => LifeEvent::StartFailed(script, error.map_or_else(|| "its setup contributed nothing".to_owned(), |e| e.message)),
    };
    drive(app, i, event);
    if timed_out {
        restart_later(app, &id);
    }
    if app.plugins.list[i].running() {
        dormant::note_started(app, i);
    }
}

/// How long a plugin whose start ran out of time shows its error card before it starts again, in s.
const RESTART_AFTER: f64 = 2.0;
/// Restarts a plugin gets after its start ran out of time, per window, never reset: one. It repairs
/// a false positive of our own watchdog (a busy machine at boot); official has no such watchdog and
/// restarts nothing by itself. A start that times out again stays on its error card with Reload.
const RESTARTS: u32 = 1;

/// The window's plugins whose start ran out of time: each restart still to come (the plugin, and
/// when it is due on `app.clock`), and how many each plugin had. Leaving the error card any other
/// way (Reload, disable, trust) stops its script, which drops the plugin's pending restart.
#[derive(Default)]
pub struct Restarts {
    due: Vec<(String, f64)>,
    count: std::collections::BTreeMap<String, u32>,
}

impl Restarts {
    /// The window is closing or the app is quitting: no plugin starts again on the way out.
    pub fn cancel_all(&mut self) { self.due.clear(); }
}

/// Plugin `id`'s start ran past the watchdog: it starts again in [`RESTART_AFTER`], up to
/// [`RESTARTS`] time; meanwhile its surfaces show the error card and the console says so.
fn restart_later(app: &mut App, id: &str) {
    let at = *app.clock + RESTART_AFTER;
    let restarts = &mut app.plugins.restarts;
    let n = restarts.count.entry(id.to_owned()).or_insert(0);
    if *n >= RESTARTS {
        return;
    }
    *n += 1;
    restarts.due.push((id.to_owned(), at));
    console::push(id, LogLevel::Warn, "its start ran out of time; starting it again");
    // A frame soon, whose poll sets the wake for the restart.
    if let Some(w) = app.plugins.waker.clone() {
        w();
    }
}

/// Starts again one plugin whose restart came due ([`restart_later`]) and wakes for the next. One a
/// frame: plugins that timed out together in a busy boot don't all start again in one frame.
fn poll_restarts(app: &mut App, tx: &mut Tx) -> bool {
    let now = *app.clock;
    // Read first: a `&mut` borrow of the host is a write, after which every region showing a
    // plugin surface (the sidebar, titlebar and session header) builds again.
    let id = app.plugins.restarts.due.iter().position(|(_, at)| *at <= now).map(|k| app.plugins.restarts.due.remove(k).0);
    if let Some(next) = app.plugins.restarts.due.iter().map(|(_, at)| *at).min_by(f64::total_cmp) {
        tx.wake_at(next.max(now));
    }
    let Some(i) = id.and_then(|id| app.plugins.find(&id)).filter(|&i| matches!(app.plugins.list[i].life, Life::Errored { .. })) else {
        return false;
    };
    drive(app, i, LifeEvent::Load);
    true
}

/// Explicit per-window disposal state machine so `ctx.Disposing` fires at most once per window.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum WindowDisposePhase {
    #[default]
    Running,
    Disposed,
}

/// Registered in `PluginHostFeature::register`.
pub static WINDOW_DISPOSE: opencode_kernel::Slot<WindowDisposePhase> = opencode_kernel::Slot::new();

fn fire_disposing(app: &App, half: &plugin::Half, script: &Script, reason: opencode_plugin_spec::DisposeReason) {
    let Some(vm) = script.vm_id() else { return };
    let Some(signal) = half.signals.borrow().get(&(vm, "ctx.Disposing".to_owned())).cloned() else { return };
    let reason_str = reason.as_str();
    fire_signal_on(app, half, script, signal, |ctx, vals| vals.push(ctx.new_str(reason_str)));
}

/// Fires `ctx.Disposing(reason)` on every running window-half plugin as the host window closes or
/// the application quits, then reaps non-detached resources and flushes detached child spawns.
pub fn dispose_window(app: &mut App, reason: opencode_plugin_spec::DisposeReason) {
    let slot = app.kernel.slots.get_mut(&WINDOW_DISPOSE);
    if *slot == WindowDisposePhase::Disposed {
        return;
    }
    *slot = WindowDisposePhase::Disposed;
    #[cfg(target_os = "macos")]
    if reason == opencode_plugin_spec::DisposeReason::WindowClose && !app.any_other_live_window() {
        app_half::ensure_menubar_halves(app);
    }
    for i in 0..app.plugins.list.len() {
        let half = app.plugins.list[i].half.clone();
        let vm = app.plugins.list[i].script().and_then(|s| s.vm_id()).or_else(|| half.adopted_vm.get());
        if let Some(script) = app.plugins.list[i].script() {
            fire_disposing(app, &half, script, reason);
            script.close_completions();
        }
        services::reap(&half, None);
        if let Some(vm) = vm {
            services::store::withdraw_vm(&half.id, plugin::Kind::Window, vm);
        }
        services::browser_contract::revoke_half(&half.token, None);
    }
    opencode_plugin_runtime::process::flush_detached(std::time::Duration::from_millis(300));
}

/// [`LifeEffect::Stop`]: fires `Disposing("disable")` in `script`, then withdraws what plugin `i`
/// contributed and reaps its processes; the script goes with this call.
fn stop(app: &mut App, i: usize, script: Script, sleeping: bool) {
    // Off its error card some other way first (Reload, disable, trust): no restart comes after.
    let id = app.plugins.list[i].manifest.id.clone();
    app.plugins.restarts.due.retain(|(k, _)| *k != id);
    let half = app.plugins.list[i].half.clone();
    let vm = script.vm_id().or_else(|| half.adopted_vm.get());
    fire_disposing(app, &half, &script, opencode_plugin_spec::DisposeReason::Disable);
    script.close_completions();
    drop(script);
    half.adopted_vm.set(None);
    half.in_flight_async.borrow_mut().clear();
    *half.contribs.borrow_mut() = plugin::Contribs::default();
    crate::plugin_host::contrib::bump();
    reap_plugin_surfaces(app, &half.id, &half, None);
    if let Some(vm) = vm {
        services::store::withdraw_vm(&half.id, plugin::Kind::Window, vm);
    }
    if !sleeping {
        app.plugins.clear_model_badges(&half.id, None);
    }
    app.plugins.shared.images.borrow_mut().forget(&half.id);
    app.plugins.shared.videos.borrow_mut().forget(&half.id);
    app.plugins.shared.audio.borrow_mut().forget(&half.id);
    crate::plugin_host::icons::clear_plugin(&half.id);
    app.plugins.overlay.close_for(&half.id);
    crate::plugin_host::ui::titlebar_pill::clear_plugin(app, &half.id);
    clear_transient_ui(app, &half.id, false, None);
    services::ui::clear_plugin_scroll(app, &half.id);
    opencode_ui::themes::unregister_plugin(&half.id);
    if app.settings.theme.starts_with(&format!("{}:", half.id)) {
        opencode_ui::themes::set_active(opencode_ui::themes::DEFAULT);
    }
    close_plugin_dialog_if(app, |plugin, _| plugin == &*half.id);
}

/// Reloads plugin `i` from its files now (`prepared`, when the watcher compiled them), keeping
/// hot state. A failed compile or setup keeps the running VM; a failed plugin starts again.
pub fn reload(app: &mut App, i: usize, prepared: Option<hot::Prepared>) {
    let p = &app.plugins.list[i];
    if !p.running() && !matches!(p.life, Life::Errored { .. }) {
        return;
    }
    let prepared = match prepared {
        Some(prep) => prep,
        // A folder is read again on a worker, never on the app's thread.
        None if p.origin.dir().is_some() => {
            let (origin, manifest, id, deliver) = (p.origin.clone(), p.manifest.clone(), p.manifest.id.clone(), app.deliverer());
            tasks::run(move || {
                let prepared = hot::prepare(&origin, &manifest);
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                    let Some(i) = app.plugins.find(&id) else { return };
                    match prepared {
                        Ok(prep) => reload(app, i, Some(prep)),
                        Err(e) => console::push(&id, LogLevel::Error, &e),
                    }
                    tx.instant();
                }));
            });
            return;
        }
        None => match hot::prepare(&p.origin, &p.manifest) {
            Ok(prep) => prep,
            Err(e) => return console::push(&p.manifest.id, LogLevel::Error, &e),
        },
    };
    // A folder plugin runs from what was read now; one from outside the app runs it only under an
    // OK for those bytes.
    if let Origin::Dir { dir, .. } = &p.origin {
        app.plugins.list[i].origin = Origin::Dir { dir: dir.clone(), files: prepared.files.clone().into() };
    }
    // Always discard any boot-time precompiled bundle on reload so disk edits recompile fresh.
    app.plugins.list[i].precompiled = None;
    if app.plugins.list[i].tier.needs_trust() {
        step_trust(app, i, TrustEvent::FilesChanged(prepared.hash.clone()));
        if !app.plugins.list[i].trust.allows() {
            app_half::stop(&app.plugins.list[i].manifest.id.clone());
            return drive(app, i, LifeEvent::NeedTrust);
        }
    }
    let p = &app.plugins.list[i];
    if matches!(p.life, Life::Errored { .. }) {
        return drive(app, i, LifeEvent::Reload);
    }
    *p.half.catalogs.borrow_mut() = prepared.catalogs;
    sources::intern_icons(&p.manifest.id, &prepared.files);
    drive(app, i, LifeEvent::Reload);
    let p = &app.plugins.list[i];
    let Some(script) = p.script() else { return };
    let half = p.half.clone();
    let result = cx::enter(app, || script.reload_compiled(prepared.sources, prepared.compiled, prepared.compile));
    let vm = script.vm_id();
    let id = app.plugins.list[i].manifest.id.clone();
    let outcome = match result {
        Ok(report) => {
            half.adopt(vm);
            finish_adopted(app, i, vm, None);
            console::reloaded(&id, report);
            Ok(())
        }
        Err(e) => {
            half.made.borrow_mut().take();
            Err(e.message)
        }
    };
    drive(app, i, LifeEvent::Reloaded(outcome));
}

fn reap_plugin_surfaces(app: &mut App, id: &str, half: &plugin::Half, keep_vm: Option<u64>) {
    services::reap(half, keep_vm);
    services::notifications::reap_window(app, id, keep_vm);
    services::browser_contract::revoke_half(&half.token, keep_vm);
    crate::plugin_host::native::embeds::reap_plugin(app, id, keep_vm);
    crate::plugin_host::aux_windows::reap_plugin(app, id, keep_vm);
    crate::plugin_host::services::composer_state::reap_plugin(app, id, keep_vm);
    crate::plugin_host::native::custom_diff::reap_plugin(app, id, keep_vm);
}

fn clear_transient_ui(app: &mut App, id: &std::rc::Rc<str>, only_prompts: bool, tx: Option<&mut Tx>) {
    crate::plugin_host::ui::tooltip::clear_plugin(app, id);
    crate::plugin_host::ui::dnd::clear_plugin(app, id);
    crate::plugin_host::ui::split_pane::clear_plugin(app, id);
    cx::cancel_plugin_requests(app, id, only_prompts);
    crate::plugin_host::ui::prompt_dialog::cancel_plugin(app, id, tx);
}

fn close_plugin_dialog_if(app: &mut App, pred: impl FnOnce(&str, &str) -> bool) {
    if app.plugins.dialog.as_ref().is_some_and(|d| pred(&d.plugin, &d.id)) {
        app.plugins.dialog = None;
        opencode_kernel::AppOverlays::on_overlay_closed(app, "plugin.dialog");
    }
}

fn reap_vm_resources(app: &mut App, id: &str, half: &plugin::Half, vm: Option<u64>) {
    reap_plugin_surfaces(app, id, half, vm);
    app.plugins.shared.images.borrow_mut().reap_vm(id, vm);
    app.plugins.shared.videos.borrow_mut().reap_vm(id, vm);
    app.plugins.shared.audio.borrow_mut().reap_vm(id, vm);
    services::store::withdraw_owner(id, plugin::Kind::Window, vm);
}

/// Completes host-side cleanup after `half.adopt(vm)` installed a new VM's contributions.
fn finish_adopted(app: &mut App, i: usize, vm: Option<u64>, tx: Option<&mut Tx>) {
    let id = app.plugins.list[i].manifest.id.clone();
    let half = app.plugins.list[i].half.clone();
    reap_vm_resources(app, &id, &half, vm);
    app.plugins.clear_model_badges(&id, vm);
    clear_transient_ui(app, &half.id, true, tx);
    close_plugin_dialog_if(app, |plugin, dialog_id| {
        plugin == id && !half.contribs.borrow().dialogs.iter().any(|c| c.spec.id == dialog_id)
    });
}

/// Adopts a VM swapped in by `rune-psychoscript`'s error-card Reload button (`reload_from_card`),
/// which runs inside `ScriptOptions::around` instead of `lifecycle::reload`. Without this
/// adoption, `half.contribs` keeps the previous VM's `JsFn` handles instead of the new VM's.
pub(super) fn adopt_card_reload(app: &mut App, half: &std::rc::Rc<plugin::Half>, mut tx: Option<&mut Tx>) {
    let Some(i) = app.plugins.list.iter().position(|p| std::rc::Rc::ptr_eq(&p.half, half)) else {
        half.made.borrow_mut().take();
        return;
    };
    let vm = app.plugins.list[i].script().and_then(Script::vm_id);
    if !half.adopt(vm) {
        return;
    }
    finish_adopted(app, i, vm, tx.as_deref_mut());
    bump();
    rune::Tracked::touch(&app.plugins);
    crate::plugin_host::contrib::sync(app);
    if let Some(tx) = tx {
        tx.instant();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct BadgeScopeKey {
    route: (u64, u64),
    tabs: (u64, u64),
    default_dir: (u64, u64),
    source: (u64, u64),
    sessions: (u64, u64),
    checkout: (u64, u64),
}

/// Per-window untracked badge-scope stamp (registered in `PluginHostFeature::register`).
#[derive(Default)]
pub(crate) struct BadgeScopeStamp(std::cell::Cell<Option<BadgeScopeKey>>);

pub(crate) static BADGE_SCOPE_STAMP: opencode_kernel::Slot<BadgeScopeStamp> = opencode_kernel::Slot::new();

#[cfg(not(feature = "alloc-sites"))]
fn can_fast_exit_idle(app: &App, entry_epoch: u64, entry_store_gen: u64) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    // `precompile::evict_loaded` only evicts loaded (non-dormant) plugins, which requires running VMs.
    // `shared.images.has_pending()` covers `decoding_count > 0`, including headless SVG `pending_decodes()`.
    if plugins.list.iter().any(|p| p.script().and_then(Script::vm_id).is_some())
        || entry_epoch != epoch() || plugins.last_store_gen.get() != entry_store_gen
        || !app_half::is_idle_clean(app, entry_epoch, entry_store_gen)
        || dormant::has_work(app)
        || !plugins.restarts.due.is_empty() || plugins.dormant.records.is_dirty()
        || matches!(plugins.project, project_request::State::Waiting { .. })
        || matches!(&plugins.overlay, Overlay::Popover { flyout, .. } if flyout.due().is_some())
        || plugins.watcher.is_some() || !plugins.events.borrow().is_empty()
        || !plugins.pending_requests.borrow().is_empty()
        || plugins.shared.images.borrow().has_pending()
        || plugins.shared.videos.borrow().has_pending()
        || plugins.shared.audio.borrow().has_pending()
        || crate::plugin_host::aux_windows::has_open(app)
        || (plugins.boot.is_started() && plugins.synced.get() != crate::plugin_host::contrib::epoch())
    {
        return false;
    }
    let slots = &app.kernel.slots;
    slots.try_untracked(&crate::plugin_host::native::embeds::machine::EMBEDS)
        .is_none_or(|e| e.entries.is_empty() && e.pending_cdp.is_empty() && e.inbound_messages.is_empty())
        && !services::timeline::has_render_reader(app)
        && slots.try_untracked(&services::timeline::TIMELINE_NAV)
            .is_none_or(|t| matches!(t.state, services::timeline::TimelineNavState::Idle))
}

fn maybe_mark_metrics(app: &App, now: f64) {
    static HAS_FLAG: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    if *HAS_FLAG.get_or_init(|| crate::arg("--plugin-metrics-from").is_some()) { mark(&app.plugins, now); }
}

/// Runs what is due in every plugin: finished work, timers, process output, server events,
/// store and contract changes, saved files, and steps their servers' sign-ins. At rest it enters
/// no VM.
/// `fresh`: the app's state may have moved since the last poll (`App::poll_panels`); only then
/// are the plugins' watched signals compared again.
pub fn poll(app: &mut App, fresh: bool, transcript_fresh: bool, tx: &mut Tx) -> bool {
    let entry_epoch = epoch();
    let entry_store_gen = services::store::generation();
    if fresh {
        if let Some(slot) = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP) { slot.0.set(None); }
        dormant::prune_mismatched_badges(app);
    } else if !rune::Tracked::untracked(&app.plugins).dormant.active.badge_scopes.borrow().is_empty() {
        let scope = BadgeScopeKey {
            route: (rune::Tracked::id(&app.route), rune::Tracked::version(&app.route)),
            tabs: (rune::Tracked::id(&app.tabs), rune::Tracked::version(&app.tabs)),
            default_dir: (rune::Tracked::id(&app.default_dir), rune::Tracked::version(&app.default_dir)),
            source: (rune::Tracked::id(&app.source), rune::Tracked::version(&app.source)),
            sessions: (rune::Tracked::id(&app.sessions), rune::Tracked::version(&app.sessions)),
            checkout: (rune::Tracked::id(app.checkout.tracked()), app.checkout.version()),
        };
        let changed = app.kernel.slots.try_untracked(&BADGE_SCOPE_STAMP)
            .is_none_or(|slot| slot.0.replace(Some(scope)) != Some(scope));
        if changed { dormant::prune_mismatched_badges(app); }
    }
    servers::poll_actions(app, tx);
    let now = *app.clock;
    maybe_mark_metrics(app, now);
    // Set and taken through a cell: a hover or visible-rows entry that asked for nothing writes
    // no host state, so the regions showing plugin surfaces keep (the poll that carries out what
    // it asked writes what that changes).
    let asked = app.plugins.asked.replace(false);
    let mut changed = false;
    let focused_pill = tx.focused().and_then(|k| k.strip_prefix("plugin-titlebar-"));
    if app.plugins.titlebar_focus.as_deref() != focused_pill {
        app.plugins.titlebar_focus = focused_pill.map(str::to_owned);
        changed = true;
    }
    #[cfg(not(feature = "alloc-sites"))]
    if !changed && can_fast_exit_idle(app, entry_epoch, entry_store_gen) {
        let ui_changed = crate::plugin_host::ui::tooltip::poll(app, tx)
            | crate::plugin_host::services::composer_state::poll_route(app);
        if ui_changed { rune::Tracked::touch(&app.plugins); }
        app.plugins.clock.set(now);
        return ui_changed || asked;
    }
    let perf_spans = crate::shell::perf::active_span_handle(app);
    let dormant_woke = dormant::has_work(app)
        && spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.dormant"), || dormant::poll(app, tx));
    changed |= dormant_woke | poll_restarts(app, tx);
    if app.plugins.boot.later().is_empty() { dormant::save(app); }
    changed |= spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_VM, Some("plugin:app_half"), || app_half::poll(app, now, tx));
    #[cfg(feature = "alloc-sites")]
    super::memory::publish_vms(app);
    project_request::poll(app, tx);
    // In non-realtime headless `--snap` runs only, settle pending async SVG decodes with a
    // bounded barrier before polling (without holding the image-store borrow across yields).
    #[cfg(not(target_arch = "wasm32"))]
    if crate::headless() && !crate::realtime() {
        let pending = app.plugins.shared.images.borrow().pending_decodes();
        if !pending.is_empty() {
            let deadline = rune::time::now() + std::time::Duration::from_millis(2500);
            while !pending.iter().all(rune::Image::is_ready) && rune::time::now() < deadline {
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }
    // Images, videos, and audio clips that landed or settled: dependent surfaces read them again.
    let changed_before_images = changed;
    let (img_changed, media_changed, post_img_changed, audio_levels, video_changes, embed_messages) =
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.media"), || {
            let img_c = app.plugins.shared.images.borrow_mut().poll();
            let (vid_c, video_c) = { let mut v = app.plugins.shared.videos.borrow_mut(); (v.poll(), v.take_changed()) };
            let (aud_c, audio_lv) = { let mut a = app.plugins.shared.audio.borrow_mut(); (a.poll(), a.take_level_updates()) };
            let mut post_c = crate::plugin_host::ui::tooltip::poll(app, tx) | crate::plugin_host::native::embeds::poll(app, tx);
            let embed_m = crate::plugin_host::native::embeds::take_messages(app);
            post_c |= crate::plugin_host::services::timeline::poll(app, tx) | crate::plugin_host::services::composer_state::poll_route(app);
            // A flyout row's aim came due: the row under the resting pointer takes over.
            if let Overlay::Popover { flyout, .. } = &app.plugins.overlay
                && let Some((attempt, due)) = flyout.due()
                && now + 1e-9 >= due
            {
                requests::step_flyout(app, None, FlyoutEvent::AimDue { attempt }, tx);
                post_c = true;
            }
            for (i, event) in app.plugins.watcher.as_ref().map(hot::Watcher::take).unwrap_or_default() {
                let hot = std::mem::replace(&mut app.plugins.list[i].hot, Hot::Idle);
                let (hot, effects) = hot.step(event);
                app.plugins.list[i].hot = hot;
                for effect in effects {
                    match effect {
                        HotEffect::Prewarm => if let Some(script) = app.plugins.list[i].script() { cx::enter(app, || script.prewarm()); },
                        HotEffect::Swap(prepared) => reload(app, i, Some(*prepared)),
                        HotEffect::Report(e) => console::push(&app.plugins.list[i].manifest.id, LogLevel::Error, &e),
                    }
                    post_c = true;
                }
            }
            (img_c, vid_c | aud_c, post_c, audio_lv, video_c, embed_m)
        });
    changed |= img_changed | media_changed | post_img_changed;
    const MAX_DRAIN_PER_POLL: usize = 64;
    let bounded = !crate::headless() || crate::harness_writes();
    let events = {
        let mut q = app.plugins.events.borrow_mut();
        if bounded && q.len() > MAX_DRAIN_PER_POLL {
            tx.wake_after(std::time::Duration::ZERO);
            q.drain(..MAX_DRAIN_PER_POLL).collect()
        } else {
            std::mem::take(&mut *q)
        }
    };
    let has_any_catch_up = !app.plugins.dormant.catch_up.is_empty();
    let active_srv = (!events.is_empty() || has_any_catch_up).then(|| services::session::server_id(crate::servers::runtime::active(app)));
    let proc_limit = bounded.then_some(MAX_DRAIN_PER_POLL);
    let pre_loop_dirty = changed_before_images || post_img_changed;
    let loop_entry_epoch = epoch();
    let loop_entry_store_gen = services::store::generation();
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    for i in 0..app.plugins.list.len() {
        let (vm, before, label, broadcast_pending, run_watches, has_catch_up, has_work) = {
            let p = &app.plugins.list[i];
            let Some(vm) = p.script().and_then(Script::vm_id) else { continue };
            let half = &p.half;
            let label = perf_spans.as_ref().map(|_| spans::bundled_plugin_label(p.tier, &p.manifest.id));
            let broadcast_pending = half.host_window_closed_seq.get() != cur_closed_seq || half.workspace_removed_seq.get() != cur_removed_seq;
            let run_watches = !half.signals.borrow().is_empty()
                && (fresh || (transcript_fresh && half.watches_transcript()) || pre_loop_dirty || epoch() != loop_entry_epoch || services::store::generation() != entry_store_gen || broadcast_pending);
            let has_catch_up = has_any_catch_up && app.plugins.dormant.catch_up.contains_key(&*half.id);
            let has_work = run_watches || half.procs.has_pending() || half.watchers.has_pending()
                || half.sockets.has_pending() || has_catch_up
                || (!events.is_empty() && !half.events.borrow().is_empty())
                || video_changes.iter().any(|(id, _)| *id == *half.id)
                || audio_levels.iter().any(|lv| lv.plugin == *half.id && lv.vm == Some(vm))
                || embed_messages.iter().any(|(id, mvm, _, _)| *id == half.id && *mvm == Some(vm));
            (vm, half.epoch.get(), label, broadcast_pending, run_watches, has_catch_up, has_work)
        };
        let mut ran = if has_work {
            let half = app.plugins.list[i].half.clone();
            spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_EVENTS, label, || {
                let mut ran = false;
                let (proc_events, proc_more) = services::process::drain_bounded(&half, vm, proc_limit);
                for (signal, args) in proc_events { ran |= fire_value(app, i, signal, args); }
                let (watch_events, watch_more) = services::workspace::drain(&half, vm);
                for (signal, args) in watch_events { ran |= fire_value(app, i, signal, args); }
                let (ws_events, ws_more) = services::websocket::drain(&half, vm);
                for (signal, payload) in ws_events {
                    ran |= fire_with_args(app, i, signal, |ctx, vals| vals.extend(payload.into_js_args(ctx)));
                }
                if proc_more { tx.wake_after(std::time::Duration::ZERO); }
                if (watch_more || ws_more) && let Some(w) = &app.plugins.waker { w(); }
                // Taken only when there is some: a write to the host rebuilds every region showing it.
                let caught = if has_catch_up { app.plugins.dormant.catch_up.remove(&*half.id).unwrap_or_default() } else { Vec::new() };
                if !half.events.borrow().is_empty() && (!caught.is_empty() || !events.is_empty()) {
                    for (srv, ty, data) in caught.iter().chain(&events) {
                        let listeners: Vec<JsVal> = half.events.borrow().iter().filter(|(v, prefix, server, _)| {
                            *v == vm && ty.starts_with(prefix.as_str()) && match server.as_deref() {
                                Some("*") => true,
                                Some(f) => f == srv,
                                None => active_srv.as_deref() == Some(srv.as_str()),
                            }
                        }).map(|(_, _, _, s)| s.clone()).collect();
                        for signal in listeners {
                            let event = services::map([("type", Data::String(ty.clone())), ("data", services::json_to_data(data)), ("serverId", Data::String(srv.clone()))]);
                            ran |= fire_value(app, i, signal, Data::List(vec![event]));
                        }
                    }
                }
                for (plugin_id, handle_id) in &video_changes {
                    if *plugin_id == *half.id { ran |= fire_named(app, i, "Video.Changed", Data::Integer(i64::from(*handle_id))); }
                }
                for lv in &audio_levels {
                    if lv.plugin == *half.id && lv.vm == Some(vm) {
                        ran |= fire_named(app, i, &format!("Audio.Capture.{}.Level", lv.capture_id), Data::Number(lv.level));
                    }
                }
                for (plugin_id, msg_vm, embed_id, payload) in &embed_messages {
                    if *plugin_id == half.id && *msg_vm == Some(vm) {
                        ran |= fire_named(app, i, "Embeds.Message", Data::List(vec![Data::String(embed_id.clone()), payload.clone()]));
                    }
                }
                if run_watches || (ran && !half.signals.borrow().is_empty()) {
                    ran |= services::fire_watched(app, i, vm);
                }
                ran
            })
        } else {
            false
        };
        // Always advance watermarks even for unsubscribed plugins so broadcast_pending never spins.
        if broadcast_pending {
            let half = &app.plugins.list[i].half;
            half.host_window_closed_seq.set(cur_closed_seq);
            half.workspace_removed_seq.set(cur_removed_seq);
        }
        let p = &app.plugins.list[i];
        let Some(script) = p.script() else { continue };
        ran |= spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_VM, label, || cx::enter(app, || script.poll(now, tx)));
        changed |= p.half.epoch.get() != before || (!p.half.owns_redraw && ran);
    }
    if services::store::generation() != loop_entry_store_gen {
        tx.wake_after(std::time::Duration::ZERO);
    }
    if !app.plugins.pending_requests.borrow().is_empty() {
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.requests"), || requests::carry_out_bounded(app, tx, proc_limit));
    }
    let sync_changed = crate::plugin_host::aux_windows::has_open(app)
        && spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.aux_windows"), || crate::plugin_host::aux_windows::sync_renders(app, tx));
    let slept = !dormant_woke && dormant::poll_active_sleep(app, tx);
    let exit_store_gen = services::store::generation();
    let store_changed = app.plugins.last_store_gen.replace(exit_store_gen) != exit_store_gen;
    changed |= slept || sync_changed || entry_epoch != epoch() || store_changed;
    // What a plugin shows lives in its VM, which `Tracked` can't see: a poll that changed what
    // plugins draw marks the host written, so the regions that show plugin surfaces build again.
    if changed { rune::Tracked::touch(&app.plugins); }
    app.plugins.clock.set(now);
    let contrib_ep = crate::plugin_host::contrib::epoch();
    if app.plugins.boot.is_started() && app.plugins.synced.get() != contrib_ep {
        app.plugins.synced.set(contrib_ep);
        spans::record_opt(perf_spans.as_ref(), spans::POLL_PLUGINS_MEDIA_REQ, Some("plugin_host.contrib_sync"), || crate::plugin_host::contrib::sync(app));
    }
    changed || asked
}

fn fire_signal_on(
    app: &App,
    half: &plugin::Half,
    script: &Script,
    signal: JsVal,
    push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>),
) -> bool {
    let Some(vm) = script.vm_id() else { return false };
    let Some(fire) = half.fire.borrow().get(&vm).cloned() else { return false };
    cx::enter(app, || {
        script.spawn_fn_with(&fire, move |ctx| { let mut vals = vec![signal.val(ctx)]; push(ctx, &mut vals); vals }, None).is_ok()
    })
}

/// Fires `signal` on plugin `i`'s running VM, letting `push` append JS arguments after `signal`.
fn fire_with_args(app: &App, i: usize, signal: JsVal, push: impl FnOnce(&mut HostCtx<'_>, &mut Vec<Val>)) -> bool {
    let p = &app.plugins.list[i];
    p.script().is_some_and(|script| fire_signal_on(app, &p.half, script, signal, push))
}

/// Fires `signal` of plugin `i`'s running VM with `args` (a list is spread).
fn fire_value(app: &App, i: usize, signal: JsVal, args: Data) -> bool {
    let items = match args { Data::List(items) => items, other => vec![other] };
    fire_with_args(app, i, signal, |ctx, vals| {
        vals.reserve(items.len());
        vals.extend(items.iter().map(|item| item.to_val(ctx)));
    })
}

/// Fires plugin `i`'s host signal `name` with `payload`, if its running VM made it.
pub fn fire_named(app: &App, i: usize, name: &str, payload: Data) -> bool {
    let p = &app.plugins.list[i];
    let Some(vm) = p.script().and_then(Script::vm_id) else { return false };
    let Some(signal) = p.half.signals.borrow().get(&(vm, name.to_owned())).cloned() else { return false };
    fire_value(app, i, signal, payload)
}

/// Settings › Plugins' switch: turns plugin `id` off, or on (asking for trust first when its
/// files need an OK the user hasn't given).
pub fn toggle(app: &mut App, id: &str, tx: &mut Tx) {
    tx.instant();
    let Some(i) = app.plugins.find(id) else { return };
    let p = &app.plugins.list[i];
    match &p.life {
        Life::Running(_) | Life::Reloading(_) | Life::Errored { .. } | Life::AwaitingTrust | Life::Dormant => {
            dormant::forget(app, id);
            drive(app, i, LifeEvent::Disable);
            app_half::stop(id);
            server_sources::forget(id);
            app.plugins.disabled.insert(id.to_owned());
            // A plugin from outside the app: the OK goes with the switch, so on again asks again.
            step_trust(app, i, TrustEvent::Revoke);
        }
        Life::Disabled => {
            let allows = p.trust.allows();
            app.plugins.disabled.remove(id);
            if allows {
                drive(app, i, LifeEvent::Load);
            } else {
                step_trust(app, i, TrustEvent::Ask);
                drive(app, i, LifeEvent::NeedTrust);
            }
        }
        Life::Discovered | Life::Loading | Life::Refused(_) => return,
    }
    save_record(app, id, None);
}

/// Steps plugin `i`'s trust with `event` and carries out what the step asks for.
pub fn step_trust(app: &mut App, i: usize, event: TrustEvent) {
    let trust = std::mem::replace(&mut app.plugins.list[i].trust, Trust::NotNeeded);
    let (trust, effects) = trust.step(event);
    app.plugins.list[i].trust = trust;
    let id = app.plugins.list[i].manifest.id.clone();
    for effect in effects {
        match effect {
            TrustEffect::Save(hash) => {
                app.plugins.disabled.remove(&id);
                app.plugins.trusted.insert(id.clone(), hash);
                let who = id.clone();
                save_record(app, &id, Some(Box::new(move |app: &mut App, tx: &mut Tx, result| {
                    if let Some(i) = app.plugins.find(&who) {
                        step_trust(app, i, TrustEvent::Saved(result));
                    }
                    tx.instant();
                })));
            }
            // The caller writes the record (with the switch it changed).
            TrustEffect::Forget => { app.plugins.trusted.remove(&id); }
            TrustEffect::Load => drive(app, i, LifeEvent::Load),
            TrustEffect::Report(e) => console::push(&id, LogLevel::Error, &e),
        }
    }
}
