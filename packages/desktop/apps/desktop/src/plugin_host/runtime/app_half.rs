//! `AppPluginHost`: each plugin's app half (`app.js`), once per process. Every window runs on
//! the UI thread, so the halves live in a thread-local the windows share: the first window that
//! loads a plugin starts its app half, and every window's poll offers to poll the halves, which
//! run at most once per tick of the frame clock however many windows are open.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::{Arc, OnceLock};
use std::sync::atomic::{AtomicU64, Ordering};
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

use opencode_plugin_spec::{DisposeReason, Manifest};
use rune::Tx;
use rune_psychoscript::{Compiled, Data, JsFn, LogLevel, Script, Sources};

use opencode_plugin_runtime::machines::LiveVm;
use super::{engine::{self, ErasedCompiled, as_script, box_compiled, box_script, clone_compiled}, plugin::{Half, Kind}, vm};
use crate::{App, plugin_host::{Catalogs, Origin, Tier, console, cx, services}};

/// Identity of the immutable source snapshot an [`AppHalf`]'s cached [`Compiled`] bundle came from,
/// so a window half only reuses bytecode matching the exact same embedded table or disk snapshot.
#[derive(Clone)]
pub(super) enum OriginKey {
    Embedded {
        files: &'static [(&'static str, &'static str)],
        psbc: &'static [(&'static str, &'static [u8])],
    },
    Dir(Arc<[(String, String)]>),
}

impl OriginKey {
    pub(super) fn from_origin(origin: &Origin) -> Self {
        match origin {
            Origin::Embedded { files, psbc, .. } => Self::Embedded { files, psbc },
            Origin::Dir { files, .. } => Self::Dir(files.clone()),
        }
    }

    pub(super) fn matches(&self, origin: &Origin) -> bool {
        match (self, origin) {
            (
                Self::Embedded { files: a, psbc: ap },
                Origin::Embedded { files: b, psbc: bp, .. },
            ) => std::ptr::eq(*a, *b) && std::ptr::eq(*ap, *bp),
            (Self::Dir(a), Origin::Dir { files: b, .. }) => Arc::ptr_eq(a, b),
            _ => false,
        }
    }
}

pub struct AppHalf {
    pub script: Box<dyn LiveVm>,
    pub half: Rc<Half>,
    updater_rev: Cell<u64>,
    last_polled_version: Cell<u64>,
    compiled: RefCell<Option<(OriginKey, ErasedCompiled)>>,
}

/// Process-wide counter bumped whenever any app-half waker fires or an app half starts/stops,
/// so every window's quiescent gate observes app-half activity in O(1).
static APP_HALF_WAKE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Shared monotonic origin for process-wide app halves (`rune::time::Instant`, `wasm32`-safe)
/// so every window drives `AppHalf` on one clock domain regardless of each window's `wall_start`.
static APP_CLOCK_ORIGIN: OnceLock<rune::time::Instant> = OnceLock::new();

#[inline]
fn use_shared_clock() -> bool {
    !crate::headless() || crate::realtime()
}

/// Process-wide clock seconds for `AppHalf`.
///
/// Uses a single shared monotonic origin in live / realtime runs (so multi-window apps with
/// distinct per-window `wall_start` epochs never fight over `AppHalf`'s scheduler clock) and falls
/// back to the calling window's virtual `window_now` in non-realtime headless runs.
#[inline]
pub(super) fn clock_now(window_now: f64) -> f64 {
    if use_shared_clock() {
        APP_CLOCK_ORIGIN.get_or_init(rune::time::now).elapsed().as_secs_f64()
    } else {
        window_now
    }
}

#[inline]
fn bump_wake_seq() {
    APP_HALF_WAKE_SEQ.fetch_add(1, Ordering::Release);
}

/// Explicit shutdown state machine for the process-wide app halves.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum AppQuitPhase {
    #[default]
    Running,
    BeforeQuitFired,
    Disposed,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug)]
enum AppQuitEvent {
    BeforeQuit,
    FinishQuit,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum AppQuitEffect {
    None,
    FireBeforeQuit,
    FireBeforeQuitAndDispose,
    Dispose,
}

#[cfg(not(target_arch = "wasm32"))]
impl AppQuitPhase {
    fn step(self, event: AppQuitEvent) -> (Self, AppQuitEffect) {
        match (self, event) {
            (Self::Running, AppQuitEvent::BeforeQuit) => (Self::BeforeQuitFired, AppQuitEffect::FireBeforeQuit),
            (Self::Running, AppQuitEvent::FinishQuit) => (Self::Disposed, AppQuitEffect::FireBeforeQuitAndDispose),
            (Self::BeforeQuitFired, AppQuitEvent::FinishQuit) => (Self::Disposed, AppQuitEffect::Dispose),
            (state, _) => (state, AppQuitEffect::None),
        }
    }
}

/// Snapshot of menubar inputs at the last `menubar_sig` check.
///
/// `updater_menu` hashes the updater's discrete menu phase, never its download's bytes.
/// `dynamic` is `Some((host_epoch, store_gen, updater_rev))` only when at least one running
/// app half contributes a menubar item with a dynamic JS `enabled` callback; otherwise
/// global host epochs and store writes cannot change the menubar signature and are omitted.
#[derive(Clone, Copy, PartialEq, Eq)]
struct MenubarEpoch {
    halves_len: usize,
    contrib_epoch: u64,
    updater_menu: u64,
    updater_on: bool,
    dynamic: Option<(u64, u64, u64)>,
}

thread_local! {
    static HALVES: RefCell<Vec<Rc<AppHalf>>> = const { RefCell::new(Vec::new()) };
    /// The frame clock of the last poll: a second window polling in the same tick skips.
    static POLLED: Cell<f64> = const { Cell::new(f64::NAN) };
    /// Hash of all app halves' menubar items after the last refresh.
    static MENUBAR_SIG: Cell<u64> = const { Cell::new(0) };
    /// Process-wide shutdown phase so `App.BeforeQuit` and `ctx.Disposing("quit")` fire once.
    #[cfg(not(target_arch = "wasm32"))]
    static QUIT_PHASE: Cell<AppQuitPhase> = const { Cell::new(AppQuitPhase::Running) };
    static MENUBAR_EPOCH: Cell<Option<MenubarEpoch>> = const { Cell::new(None) };
    static LAST_POLLED_WAKE_SEQ: Cell<u64> = const { Cell::new(0) };
}

/// Whether at least one process-wide app half is currently running.
#[inline]
pub(super) fn has_running() -> bool {
    HALVES.with_borrow(|h| !h.is_empty())
}

/// Starts plugin `manifest`'s app half from `sources`, unless it runs already.
///
/// App halves never render UI, so they always run with `ScriptOptions::with_ui(false)`. When
/// `compiled` is supplied (shared from batch boot or the window half via `Compiled::with_entry`),
/// the app half skips parsing/compiling completely; otherwise it compiles lazily so an app half
/// starting ahead of its window half only compiles the modules it actually `require`s.
#[allow(clippy::too_many_arguments)]
pub fn ensure(
    app: &App,
    tier: Tier,
    manifest: &Manifest,
    catalogs: Catalogs,
    origin: &Origin,
    sources: Sources,
    compiled: Option<Compiled>,
    options: Arc<serde_json::Value>,
    provenance: Option<String>,
    server: Option<Arc<str>>,
) {
    #[cfg(not(target_arch = "wasm32"))]
    if QUIT_PHASE.get() != AppQuitPhase::Running {
        return;
    }
    if !opencode_plugin_runtime::boot::runs_here(manifest, services::app::channel()) {
        return;
    }
    if HALVES.with_borrow(|h| h.iter().any(|a| *a.half.id == *manifest.id)) {
        return;
    }
    let caps = opencode_plugin_runtime::capabilities::CapabilitySet::from_manifest(manifest, tier);
    let half = Half::new(&manifest.id, Kind::App, tier, caps, options, provenance, server);
    *half.catalogs.borrow_mut() = catalogs;
    let options = vm::options(half.clone()).with_ui(false);
    let compiled = match compiled {
        Some(c) => Ok(c),
        None => sources.compile_lazy(),
    };
    let (script, cached) = match compiled {
        Ok(c) => {
            let cached = Some((OriginKey::from_origin(origin), box_compiled(c.clone())));
            let script = cx::enter(app, || {
                Script::with_compiled(&format!("{}@app", manifest.id), sources, c, options)
            });
            (script, cached)
        }
        Err(_) => {
            let script = cx::enter(app, || {
                Script::with_options(&format!("{}@app", manifest.id), sources, options)
            });
            (script, None)
        }
    };
    if let Some(w) = app.plugins.waker.clone() {
        let wrapped: rune::Waker = Arc::new(move || {
            bump_wake_seq();
            w();
        });
        script.set_waker(wrapped);
    }
    if let Some(e) = script.error() {
        let entry = manifest.app.as_deref().unwrap_or("app.js");
        console::push(&manifest.id, LogLevel::Error, &format!("{entry}: {}", e.message));
    }
    let vm = script.vm_id();
    if !half.adopt(vm) || script.error().is_some() {
        services::store::withdraw_owner(&manifest.id, Kind::App, 0, None);
    }
    HALVES.with_borrow_mut(|h| {
        h.push(Rc::new(AppHalf {
            script: box_script(script),
            half,
            updater_rev: Cell::new(0),
            last_polled_version: Cell::new(0),
            compiled: RefCell::new(cached),
        }))
    });
    bump_wake_seq();
}

/// Returns the cached [`Compiled`] module bundle for plugin `id`'s running app half when it came
/// from the exact same `origin`, allowing the window half (or a second window) to reuse already
/// compiled bytecode via `Sources::compile_from` / `Compiled::with_entry`.
pub fn compiled_for(id: &str, origin: &Origin) -> Option<Compiled> {
    HALVES.with_borrow(|h| {
        h.iter()
            .find(|a| &*a.half.id == id)
            .and_then(|a| {
                a.compiled
                    .borrow()
                    .as_ref()
                    .filter(|(key, _)| key.matches(origin))
                    .and_then(|(_, c)| clone_compiled(c))
            })
    })
}

/// If plugin `id`'s app half is already running, promotes its cached [`Compiled`] bundle to the
/// eagerly compiled `compiled` bundle when its `OriginKey` matches `origin`, and returns `true`.
/// Returns `false` when no app half is running yet for `id`.
pub fn upgrade_compiled(id: &str, origin: &Origin, compiled: &Compiled) -> bool {
    HALVES.with_borrow(|h| {
        let Some(a) = h.iter().find(|a| &*a.half.id == id) else {
            return false;
        };
        let mut slot = a.compiled.borrow_mut();
        if slot.as_ref().is_some_and(|(key, _)| key.matches(origin)) {
            *slot = Some((OriginKey::from_origin(origin), box_compiled(compiled.clone())));
        }
        true
    })
}

/// Drops cached post-boot [`Compiled`] bytecode bundles on running app halves whose window
/// halves no longer need them (`keep(id)` is `false`). Any window half that later wakes or
/// loads compiles on demand via `lifecycle::compile_sources` or `precompile`.
pub(super) fn evict_compiled(keep: impl Fn(&str) -> bool) -> usize {
    HALVES.with_borrow(|h| {
        let mut evicted = 0usize;
        for a in h {
            if !keep(&a.half.id) && a.compiled.borrow_mut().take().is_some() {
                evicted += 1;
            }
        }
        evicted
    })
}

/// Whether plugin `id`'s app half runs.
pub fn runs(id: &str) -> bool {
    HALVES.with_borrow(|h| h.iter().any(|a| &*a.half.id == id))
}

/// Stops plugin `id`'s app half (it turned off, slept, or lost trust).
pub fn stop(id: &str) {
    if has_running() && let Some(eng) = engine::ready_any() { (eng.stop_app_half)(id); }
}

pub(super) fn stop_impl(id: &str) {
    let gone = HALVES.with_borrow_mut(|h| h.iter().position(|a| &*a.half.id == id).map(|i| h.remove(i)));
    if let Some(a) = gone {
        fire_half_signal(&a, None, "ctx.Disposing", Some(Data::String(DisposeReason::Disable.as_str().to_owned())));
        if let Some(s) = as_script(&*a.script) { s.close_completions(); }
        services::reap(&a.half, None);
        a.half.clear_stopped_vm();
        services::notifications::reap_app(id);
        services::store::withdraw_owner(id, Kind::App, 0, None);
        bump_wake_seq();
        crate::plugin_host::contrib::bump();
    }
}

/// Fires `App.BeforeQuit` once across all running app halves during shutdown, giving plugins a
/// bounded synchronous cleanup window and flushing any detached child process spawns.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn before_quit_impl(app: Option<&App>) {
    let (next, effect) = QUIT_PHASE.get().step(AppQuitEvent::BeforeQuit);
    QUIT_PHASE.set(next);
    if effect == AppQuitEffect::FireBeforeQuit {
        run_before_quit(app);
    }
}

/// Completes process-wide plugin shutdown: ensures `App.BeforeQuit` ran, fires
/// `ctx.Disposing("quit")` on every app half, reaps non-detached resources, flushes detached
/// spawns, and removes per-plugin temp directories.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn finish_quit_impl(app: Option<&App>) {
    let (next, effect) = QUIT_PHASE.get().step(AppQuitEvent::FinishQuit);
    QUIT_PHASE.set(next);
    match effect {
        AppQuitEffect::None => {}
        AppQuitEffect::FireBeforeQuit => run_before_quit(app),
        AppQuitEffect::FireBeforeQuitAndDispose => {
            run_before_quit(app);
            run_dispose_all(app);
        }
        AppQuitEffect::Dispose => run_dispose_all(app),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn run_before_quit(app: Option<&App>) {
    HALVES.with_borrow(|halves| {
        let mut any = false;
        for a in halves {
            any |= fire_half_signal(a, app, "App.BeforeQuit", None);
        }
        if any {
            let clock = if use_shared_clock() {
                clock_now(0.0)
            } else {
                let now = POLLED.get();
                if now.is_finite() { now } else { 0.0 }
            };
            let mut tx = Tx::default();
            for _ in 0..8 {
                let mut progressed = false;
                for a in halves {
                    progressed |= as_script(&*a.script).is_some_and(|s| with_optional_app(app, || s.poll(clock, &mut tx)));
                }
                if !progressed {
                    break;
                }
            }
        }
    });
    #[cfg(not(target_arch = "wasm32"))]
    opencode_plugin_runtime::process::flush_detached(Duration::from_millis(500));
}

#[cfg(not(target_arch = "wasm32"))]
fn run_dispose_all(app: Option<&App>) {
    let halves = HALVES.with_borrow_mut(std::mem::take);
    if !halves.is_empty() {
        crate::plugin_host::contrib::bump();
    }
    for a in halves {
        fire_half_signal(&a, app, "ctx.Disposing", Some(Data::String(DisposeReason::Quit.as_str().to_owned())));
        if let Some(s) = as_script(&*a.script) { s.close_completions(); }
        services::reap(&a.half, None);
        a.half.clear_stopped_vm();
        services::store::withdraw_owner(&a.half.id, Kind::App, 0, None);
    }
    opencode_plugin_runtime::process::flush_detached(Duration::from_millis(500));
    services::app_meta::cleanup_temp_dirs();
}

fn with_optional_app<R>(app: Option<&App>, f: impl FnOnce() -> R) -> R {
    match app {
        Some(a) => cx::enter(a, f),
        None => f(),
    }
}

fn fire_half_signal(a: &AppHalf, app: Option<&App>, name: &str, payload: Option<Data>) -> bool {
    let Some(vm) = a.script.vm_id() else { return false };
    let Some(signal) = a.half.signal(vm, name) else {
        return false;
    };
    let Some(fire) = a.half.fire.borrow().get(&vm).cloned() else { return false };
    let Some(script) = as_script(&*a.script) else { return false };
    with_optional_app(app, || { script.spawn_fn_with(
                &fire,
                move |ctx| {
                    let mut vals = Vec::with_capacity(if payload.is_some() { 2 } else { 1 });
                    vals.push(signal.val(ctx));
                    if let Some(ref data) = payload {
                        vals.push(data.to_val(ctx));
                    }
                    vals
                },
                None,
            )
            .is_ok()
    })
}

/// Earliest armed JS timer or live deferred-task deadline across all running process-wide app
/// halves (on the shared [`clock_now`] domain).
pub(super) fn next_timer_at() -> Option<f64> {
    HALVES.with_borrow(|halves| {
        halves
            .iter()
            .filter_map(|a| a.script.next_deadline())
            .reduce(f64::min)
    })
}

/// Probes process-wide app halves in a single pass at `app_now` (from [`clock_now`]), returning
/// `(clean, earliest_next_deadline)` on the shared app-half clock domain.
///
/// `clean` is true when app halves have zero pending events, signals, askpass listeners, due
/// timers/deferred tasks, or waker/script-version advances at `app_now`, and (when a native
/// menubar is active) `MENUBAR_EPOCH` already matches the current narrow menubar epoch.
pub(super) fn probe_idle(
    app: &App,
    app_now: f64,
    entry_epoch: u64,
    entry_store_gen: u64,
) -> (bool, Option<f64>) {
    let menubar_active = crate::menubar::is_active();
    #[cfg(not(target_arch = "wasm32"))]
    let askpass_clean = !services::askpass::has_listeners();
    #[cfg(target_arch = "wasm32")]
    let askpass_clean = true;
    HALVES.with_borrow(|halves| {
        if halves.is_empty() {
            if !menubar_active || !askpass_clean { return (askpass_clean, None); }
            let updater_on = crate::updater::shared_enabled();
            let epoch = menubar_epoch(halves, entry_epoch, entry_store_gen, 0, updater_on);
            return (MENUBAR_EPOCH.get() == Some(epoch), None);
        }
        let updater_rev = crate::updater::revision_untracked(app);
        let menubar_clean = if menubar_active {
            let updater_on = crate::updater::shared_enabled();
            let epoch = menubar_epoch(halves, entry_epoch, entry_store_gen, updater_rev, updater_on);
            MENUBAR_EPOCH.get() == Some(epoch)
        } else {
            true
        };
        let mut clean = menubar_clean
            && askpass_clean
            && APP_HALF_WAKE_SEQ.load(Ordering::Acquire) == LAST_POLLED_WAKE_SEQ.get();
        let cur_closed_seq = services::app_meta::host_window_closed_seq();
        let cur_removed_seq = services::app_meta::workspace_removed_seq();
        let mut earliest: Option<f64> = None;
        for a in halves {
            if let Some(t) = a.script.next_deadline() {
                earliest = Some(earliest.map_or(t, |cur| cur.min(t)));
                clean &= app_now + 1e-6 < t;
            }
            if clean {
                #[cfg(not(target_arch = "wasm32"))]
                let procs_clean = !a.half.procs.has_pending();
                #[cfg(target_arch = "wasm32")]
                let procs_clean = true;
                clean = a.updater_rev.get() == updater_rev
                    && a.half.host_window_closed_seq.get() == cur_closed_seq
                    && a.half.workspace_removed_seq.get() == cur_removed_seq
                    && procs_clean
                    && !a.half.watchers.has_pending()
                    && !a.half.sockets.has_pending()
                    && a.script.version() == a.last_polled_version.get();
            }
        }
        (clean, earliest)
    })
}

/// Polls every app half once per tick on the shared [`clock_now`] domain.
pub(super) fn poll_impl(app: &App, window_now: f64, tx: &mut Tx) -> bool {
    let app_now = clock_now(window_now);
    let entry_wake_seq = APP_HALF_WAKE_SEQ.load(Ordering::Acquire);
    if POLLED.get() == app_now && entry_wake_seq == LAST_POLLED_WAKE_SEQ.get() {
        return false;
    }
    POLLED.set(app_now);
    let updater_rev = crate::updater::revision_untracked(app);
    #[cfg(not(target_arch = "wasm32"))]
    let any_askpass = services::askpass::has_listeners();
    let cur_closed_seq = services::app_meta::host_window_closed_seq();
    let cur_removed_seq = services::app_meta::workspace_removed_seq();
    let changed = HALVES.with_borrow(|halves| {
        halves.iter().fold(false, |changed, a| {
            let before = a.half.epoch.get();
            let vm = a.script.vm_id().unwrap_or(0);
            #[cfg(not(target_arch = "wasm32"))]
            let mut fired = if a.half.procs.has_pending() {
                services::process::drain(&a.half, vm)
            } else {
                Vec::new()
            };
            #[cfg(target_arch = "wasm32")]
            let mut fired = Vec::new();
            let watch_more = if a.half.watchers.has_pending() {
                let (watches, more) = services::workspace::drain(&a.half, vm);
                fired.extend(watches);
                more
            } else {
                false
            };
            #[cfg(not(target_arch = "wasm32"))]
            if any_askpass {
                for (name, args) in services::askpass::drain(&a.half, vm) {
                    if let Some(sig) = a.half.signal(vm, &name) {
                        fired.push((sig, args));
                    }
                }
            }
            #[cfg(not(target_arch = "wasm32"))]
            if a.updater_rev.get() != updater_rev {
                a.updater_rev.set(updater_rev);
                if let Some(sig) = a.half.signal(vm, "Updater.StateChanged") {
                    fired.push((sig, crate::updater::state_data(app)));
                }
            }
            if a.half.host_window_closed_seq.get() != cur_closed_seq {
                let (closed_seq, closed_counts) = services::app_meta::host_window_closed_since(a.half.host_window_closed_seq.get());
                a.half.host_window_closed_seq.set(closed_seq);
                if !closed_counts.is_empty()
                    && let Some(sig) = a.half.signal(vm, "App.HostWindowClosed")
                {
                    for remaining in closed_counts {
                        fired.push((sig.clone(), Data::Integer(remaining as i64)));
                    }
                }
            }
            if a.half.workspace_removed_seq.get() != cur_removed_seq {
                let (rem_seq, removed_ws) = services::app_meta::workspace_removed_since(a.half.workspace_removed_seq.get());
                a.half.workspace_removed_seq.set(rem_seq);
                if !removed_ws.is_empty()
                    && let Some(sig) = a.half.signal(vm, "Workspace.Removed")
                {
                    for (server, directory) in removed_ws.into_iter().filter(|(s, _)| services::origin_allows_server(a.half.server.as_deref(), s)) {
                        fired.push((
                            sig.clone(),
                            services::map([("server", Data::String(server)), ("directory", Data::String(directory))]),
                        ));
                    }
                }
            }
            for (signal, args) in fired {
                if let Some(fire) = a.half.fire.borrow().get(&vm).cloned() {
                    let args = match args {
                        Data::List(items) => items,
                        other => vec![other],
                    };
                    if let Some(s) = as_script(&*a.script) { cx::enter(app, || {
                        s.spawn_fn_with(
                                &fire,
                                move |ctx| {
                                    let mut vals = Vec::with_capacity(1 + args.len());
                                    vals.push(signal.val(ctx));
                                    for item in &args {
                                        vals.push(item.to_val(ctx));
                                    }
                                    vals
                                },
                                None,
                            )
                            .ok();
                    }); }
                }
            }
            let mut ws_ran = false;
            let (ws_events, ws_more) = if a.half.sockets.has_pending() {
                services::websocket::drain(&a.half, vm)
            } else {
                (Vec::new(), false)
            };
            for (signal, payload) in ws_events {
                if let Some(fire) = a.half.fire.borrow().get(&vm).cloned() {
                    ws_ran |= as_script(&*a.script).is_some_and(|s| cx::enter(app, || {
                        s.spawn_fn_with(
                                &fire,
                                move |ctx| {
                                    let mut vals = vec![signal.val(ctx)];
                                    vals.extend(payload.into_js_args(ctx));
                                    vals
                                },
                                None,
                            )
                            .is_ok()
                    }));
                }
            }
            if (watch_more || ws_more) && let Some(w) = &app.plugins.waker {
                w();
            }
            let ran = as_script(&*a.script).is_some_and(|s| cx::enter(app, || s.poll(app_now, tx))) || ws_ran;
            a.last_polled_version.set(a.script.version());
            changed || before != a.half.epoch.get() || (!a.half.owns_redraw && ran)
        })
    });
    LAST_POLLED_WAKE_SEQ.set(entry_wake_seq);
    if crate::menubar::is_active() {
        let updater_on = crate::updater::shared_enabled();
        let epoch = HALVES.with_borrow(|halves| {
            menubar_epoch(
                halves,
                crate::plugin_host::epoch(),
                services::store::generation(),
                updater_rev,
                updater_on,
            )
        });
        if (changed && epoch.dynamic.is_some()) || MENUBAR_EPOCH.get() != Some(epoch) {
            MENUBAR_EPOCH.set(Some(epoch));
            let sig = menubar_sig(app, updater_on);
            if MENUBAR_SIG.get() != sig {
                MENUBAR_SIG.set(sig);
                crate::menubar::refresh_in(Some(app));
            }
        }
    }
    changed
}

fn has_dynamic_menubar_enabled(halves: &[Rc<AppHalf>]) -> bool {
    halves.iter().any(|a| {
        a.half
            .contribs
            .borrow()
            .menubar_items
            .iter()
            .any(|c| c.key != "updater.check" && c.f("enabled").is_some())
    })
}

fn menubar_epoch(
    halves: &[Rc<AppHalf>],
    host_epoch: u64,
    store_gen: u64,
    updater_rev: u64,
    updater_on: bool,
) -> MenubarEpoch {
    let dynamic = has_dynamic_menubar_enabled(halves).then_some((host_epoch, store_gen, updater_rev));
    MenubarEpoch {
        halves_len: halves.len(),
        contrib_epoch: crate::plugin_host::contrib::epoch(),
        updater_menu: menu_phase_hash(),
        updater_on,
        dynamic,
    }
}

/// The updater's discrete menu phase (Checking…, Downloading…, Restart to Update…), hashed.
fn menu_phase_hash() -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    crate::updater::menu_item().hash(&mut h);
    h.finish()
}

fn menubar_sig(app: &App, updater_on: bool) -> u64 {
    use std::collections::HashMap;
    use std::hash::{Hash, Hasher};
    let mut h = std::hash::DefaultHasher::new();
    let halves: Vec<Rc<AppHalf>> = HALVES.with_borrow(|hs| hs.clone());
    let mut enabled_cache: HashMap<&'static str, bool> = HashMap::new();
    for a in &halves {
        let items: Vec<_> = a
            .half
            .contribs
            .borrow()
            .menubar_items
            .iter()
            .map(|c| (c.key, c.spec.clone(), c.f("enabled").cloned()))
            .collect();
        for (key, spec, enabled_fn) in items {
            key.hash(&mut h);
            spec.label.hash(&mut h);
            if key == "updater.check" {
                crate::updater::menu_item().hash(&mut h);
            }
            spec.order.hash(&mut h);
            spec.after.hash(&mut h);
            spec.bind.hash(&mut h);
            let enabled = crate::plugin_host::commands::eval_menubar_enabled(
                Some(app),
                &*a.script,
                key,
                spec.enabled,
                enabled_fn.as_ref(),
                updater_on,
            );
            enabled_cache.insert(key, enabled);
            enabled.hash(&mut h);
        }
    }
    // Include dormant app-half menubar items (matching `commands::menubar_items_in`) so
    // `updater.check` refreshes the native macOS menubar when `shared_enabled()` flips true
    // even while `updater` stays dormant.
    super::dormant::each_app_half(|_, c| {
        for item in &c.menubar_items {
            item.key.hash(&mut h);
            item.spec.label.hash(&mut h);
            if item.key == "updater.check" {
                crate::updater::menu_item().hash(&mut h);
            }
            item.spec.order.hash(&mut h);
            item.spec.after.hash(&mut h);
            item.spec.bind.hash(&mut h);
            let enabled = if item.key == "updater.check" {
                updater_on
            } else {
                item.spec.enabled.unwrap_or(true)
            };
            enabled_cache.insert(item.key, enabled);
            enabled.hash(&mut h);
        }
        None::<()>
    });
    crate::plugin_host::commands::replace_menubar_enabled_cache(enabled_cache);
    h.finish()
}

/// Ensures every dormant or deferred bundled plugin that owns native macOS menubar items (such as
/// `updater`'s Check for Updates…) has its process-wide `app_half` running before the last
/// window closes, and refreshes the macOS menubar if any started.
#[cfg(target_os = "macos")]
pub(super) fn ensure_menubar_halves(app: &mut App) {
    let mut started = false;
    let asleep_ids: Vec<String> = app
        .plugins
        .dormant
        .asleep
        .iter()
        .filter(|(_, a)| a.record.app.get("menubar_items").is_some_and(|es| !es.is_empty()))
        .map(|(id, _)| id.clone())
        .collect();
    for id in asleep_ids {
        started |= super::lifecycle::start_app_half(app, &id);
    }
    let app_ref: &App = app;
    for found in app_ref.plugins.boot.later() {
        let Some(entry) = found.manifest.app.as_deref() else {
            continue;
        };
        let id = found.manifest.id.as_str();
        if runs(id)
            || found.error.is_some()
            || !opencode_plugin_runtime::boot::runs_here(&found.manifest, services::app::channel())
            || app_ref.plugins.disabled.contains(id)
            || !super::sources::contributions(id).contains(&"MenubarItem")
            || (!found.manifest.stores.is_empty() && !crate::plugin_host::stores::answers_for(id))
        {
            continue;
        }
        super::boot::start_deferred_app_half(app_ref, found, entry);
        started |= runs(id);
    }
    if started {
        crate::menubar::refresh_in(Some(app_ref));
    }
}

/// Finds a running app half by plugin id without holding the `HALVES` borrow across callbacks.
pub fn find(id: &str) -> Option<Rc<AppHalf>> {
    HALVES.with_borrow(|h| h.iter().find(|a| &*a.half.id == id).cloned())
}

/// Invokes a pinned [`JsFn`] inside the running app half owning `vm_id`, if any.
#[allow(dead_code)]
pub fn invoke_in_vm(vm_id: u64, f: &JsFn, args: &[Data]) -> Option<Result<Data, String>> {
    let target = HALVES.with_borrow(|h| h.iter().find(|a| a.script.vm_id() == Some(vm_id)).cloned())?;
    Some(as_script(&*target.script)?.eval_fn(f, args).map_err(|e| e.message))
}

/// Runs `f` on every running app half.
pub fn each<R>(mut f: impl FnMut(&AppHalf) -> Option<R>) -> Vec<R> {
    let halves: Vec<Rc<AppHalf>> = HALVES.with_borrow(|h| h.clone());
    halves.iter().filter_map(|a| f(a)).collect()
}
