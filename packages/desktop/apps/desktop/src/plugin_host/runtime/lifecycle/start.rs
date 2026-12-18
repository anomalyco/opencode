//! Plugin startup and parallel async readiness (`stores::load`, `psbc_web::ensure_loaded`, and the
//! lazy `psychoscript` Wasm chunk), split from `lifecycle.rs` to stay below the 800-line cap.

use rune_psychoscript::{ErrorKind, Script};

use super::super::{app_half, dormant, engine, plugin, poll_state, precompile, sources, vm};
use super::{drive, reap, restart_later, sync};
use crate::App;
use crate::plugin_host::{Life, LifeEvent, Origin, bump, cx, services, stores};

/// [`LifeEffect::Start`]: plugin `i`'s stores, `.psbcpack` (on `wasm32`), lazy `psychoscript`
/// engine chunk, app half, and window half; then `Started` or `StartFailed`.
pub(super) fn start(app: &mut App, i: usize) {
    // Its first read has its saved value: its values come into memory first.
    let needs_store = !app.plugins.list[i].manifest.stores.is_empty()
        && !stores::answers_for(&app.plugins.list[i].manifest.id);
    #[cfg(target_arch = "wasm32")]
    {
        let needs_pack = super::super::psbc_web::needs_pack(app, i);
        let ready_engine = engine::ensure_ready(app, None);
        if needs_store || needs_pack || ready_engine.is_none() {
            let id = app.plugins.list[i].manifest.id.clone();
            let activation_gen = super::super::psbc_web::begin_load(app, &id);
            if ready_engine.is_none() {
                engine::request_load(app, None);
            }
            if needs_store {
                let sid = id.clone();
                stores::load(app, vec![id.clone()], false, move |app, tx| {
                    super::super::psbc_web::on_async_ready(app, &sid, activation_gen, None, tx);
                });
            }
            if needs_pack {
                let (pid, deliver) = (id.clone(), app.deliverer());
                let _ = super::super::psbc_web::ensure_loaded(&id, move |res| {
                    deliver(Box::new(move |app, tx| {
                        super::super::psbc_web::on_async_ready(
                            app,
                            &pid,
                            activation_gen,
                            res.err(),
                            tx,
                        );
                    }));
                });
            }
            return;
        }
        if let Some(eng) = ready_engine {
            (eng.start_loaded)(app, i);
        }
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if needs_store {
        let id = app.plugins.list[i].manifest.id.clone();
        stores::load(app, vec![id.clone()], false, move |app, tx| {
            if let Some(i) = app.plugins.find(&id).filter(|&i| matches!(app.plugins.list[i].life, Life::Loading)) {
                if app.plugins.disabled.contains(&id) || sync::has_pending_teardown(&id) {
                    app.plugins.list[i].life = Life::Disabled;
                    crate::plugin_host::contrib::bump();
                    bump();
                    poll_state::mark_dirty(app);
                    if id == crate::surfaces::browser::PLUGIN {
                        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
                    }
                } else if !app.plugins.list[i].trust.allows() {
                    app.plugins.list[i].life = Life::AwaitingTrust;
                    crate::plugin_host::contrib::bump();
                    bump();
                    poll_state::mark_dirty(app);
                } else if let Some(eng) = engine::ensure_ready(app, Some(tx)) {
                    (eng.start_loaded)(app, i);
                }
                rune::Tracked::touch(&app.plugins);
                tx.instant();
            }
        });
        return;
    }
    #[cfg(not(target_arch = "wasm32"))]
    if let Some(eng) = engine::ensure_ready(app, None) {
        (eng.start_loaded)(app, i);
    }
}

/// Folder name passed to `Sources::folder` for stack traces (disk directory name or plugin id).
pub(in crate::plugin_host::runtime) fn plugin_folder(origin: &Origin, id: &str) -> String {
    origin
        .dir()
        .and_then(|d| d.file_name())
        .map_or_else(|| id.to_owned(), |n| n.to_string_lossy().into_owned())
}

/// Compiles `sources`, reusing `prev` when present and decoding `.psbc` lazily for embedded plugins.
pub(in crate::plugin_host::runtime) fn compile_sources(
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
pub(in crate::plugin_host::runtime) fn start_app_half(app: &mut App, id: &str) -> bool {
    let Some(eng) = engine::ensure_ready(app, None) else { return false };
    (eng.start_app_half)(app, id)
}

pub(in crate::plugin_host::runtime) fn start_app_half_impl(app: &mut App, id: &str) -> bool {
    let Some(i) = app.plugins.find(id) else { return false };
    let p = &app.plugins.list[i];
    if !p.life.listed()
        || !opencode_plugin_runtime::boot::runs_here(&p.manifest, services::app::channel())
    {
        return false;
    }
    let Some(entry) = p.manifest.app.clone() else { return false };
    #[cfg(target_arch = "wasm32")]
    if super::super::psbc_web::needs_pack(app, i) {
        return false;
    }
    if app_half::runs(id) || !stores::answers_for(id) {
        return false;
    }
    super::super::first_screen::migrate_pairing_keep_screen_active(app, id);
    let precompiled = p.precompiled.as_ref().and_then(engine::clone_compiled);
    let (manifest, origin, tier, opts, prov) = (
        p.manifest.clone(),
        p.origin.clone(),
        p.tier,
        p.half.options.borrow().clone(),
        p.half.provenance.borrow().clone(),
    );
    let (catalogs, sources, compiled) =
        precompile::resolve_app_half(app, id, &origin, precompiled, &entry);
    app_half::ensure(app, tier, &manifest, catalogs, &origin, sources, compiled, opts, prov);
    true
}

/// Both first-frame boot and the last macOS window can start a plugin before its window half.
pub(in crate::plugin_host::runtime) fn start_deferred_app_half_impl(
    app: &App,
    found: &sources::Found,
    entry: &str,
) {
    let catalogs = found.origin.own_catalogs();
    let folder = plugin_folder(&found.origin, &found.manifest.id);
    let sources = precompile::origin_scripts(&found.manifest.id, &found.origin, &folder, entry);
    let opts = std::sync::Arc::new(
        found.options.clone().unwrap_or_else(|| serde_json::Value::Object(Default::default())),
    );
    app_half::ensure(
        app,
        found.tier,
        &found.manifest,
        catalogs,
        &found.origin,
        sources,
        None,
        opts,
        found.provenance.clone(),
    );
}

/// [`start`] once plugin `i`'s values, `.psbcpack`, and the `psychoscript` engine are ready.
pub(in crate::plugin_host::runtime) fn start_loaded_impl(app: &mut App, i: usize) {
    let id = app.plugins.list[i].manifest.id.clone();
    if app.plugins.disabled.contains(&id) || sync::has_pending_teardown(&id) {
        app.plugins.list[i].life = Life::Disabled;
        crate::plugin_host::contrib::bump();
        bump();
        poll_state::mark_dirty(app);
        #[cfg(not(target_arch = "wasm32"))]
        if id == crate::surfaces::browser::PLUGIN {
            crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
        }
        return;
    }
    if !app.plugins.list[i].trust.allows() {
        app.plugins.list[i].life = Life::AwaitingTrust;
        crate::plugin_host::contrib::bump();
        bump();
        poll_state::mark_dirty(app);
        return;
    }
    super::super::first_screen::migrate_pairing_keep_screen_active(app, &id);
    let precompiled = app.plugins.list[i].precompiled.take().and_then(|c| engine::clone_compiled(&c));
    let (manifest, origin, tier, opts, prov) = {
        let p = &app.plugins.list[i];
        (
            p.manifest.clone(),
            p.origin.clone(),
            p.tier,
            p.half.options.borrow().clone(),
            p.half.provenance.borrow().clone(),
        )
    };
    let folder = plugin_folder(&origin, &id);
    let (catalogs, sources, precompiled) =
        precompile::take_for_start(app, &id, &origin, precompiled, &folder, &manifest.entry);
    *app.plugins.list[i].half.catalogs.borrow_mut() = catalogs.clone();
    sources::intern_origin_icons(&id, &origin);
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
            let app_sources = if app_compiled.is_some() {
                sources.clone().entry(entry)
            } else {
                precompile::origin_scripts(&id, &origin, &folder, entry)
            };
            app_half::ensure(
                app,
                tier,
                &manifest,
                catalogs,
                &origin,
                app_sources,
                app_compiled,
                opts,
                prov,
            );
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
    let half: std::rc::Rc<plugin::Half> = app.plugins.list[i].half.clone();
    let vm = script.vm_id();
    let err = script.error();
    let timed_out = err.as_ref().is_some_and(|e| e.kind == ErrorKind::Timeout);
    let adopted = half.adopt(vm);
    let keep_vm = if err.is_none() && adopted { vm } else { None };
    reap::reap_vm_resources(app, &id, &half, keep_vm);
    let boxed = engine::box_script(script);
    let event = match (err, adopted) {
        (None, true) => LifeEvent::Started(boxed),
        (error, _) => LifeEvent::StartFailed(
            Some(boxed),
            error.map_or_else(|| "its setup contributed nothing".to_owned(), |e| e.message),
        ),
    };
    drive(app, i, event);
    if let Some(started_vm) = keep_vm
        && app
            .plugins
            .list
            .get(i)
            .and_then(|p| p.script())
            .and_then(opencode_plugin_runtime::machines::LiveVm::vm_id)
            != Some(started_vm)
    {
        services::store::withdraw_vm(&id, plugin::Kind::Window, started_vm);
    }
    if timed_out {
        restart_later(app, &id);
    }
    if app.plugins.list[i].running() {
        dormant::note_started(app, i);
    }
    #[cfg(not(target_arch = "wasm32"))]
    if id == crate::surfaces::browser::PLUGIN {
        crate::surfaces::browser::rpc::on_browser_plugin_changed(app);
    }
}