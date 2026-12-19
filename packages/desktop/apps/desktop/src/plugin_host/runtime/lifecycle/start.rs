//! Plugin startup and parallel async readiness (`stores::load`, `psbc_web::ensure_loaded`, and the
//! lazy `psychoscript` Wasm chunk), split from `lifecycle.rs` to stay below the 800-line cap.
//!
//! All startup orchestration runs behind [`PluginLifecycleHost`] / [`PluginLifecycleVmHost`]; only
//! the three 1-line `engine::PsychoscriptEngine` function-pointer forwarders at the bottom accept
//! concrete `App`.

#![forbid(unsafe_code)]

use std::sync::Arc;

use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::{Found, Origin};
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;
use rune_psychoscript::{Compiled, Sources};
use serde_json::{Map, Value};

#[cfg(not(target_arch = "wasm32"))]
use super::host::{PluginLifeKind, RoAction as R};
use super::host::{
    AppHalfEnsure, FindPlugin, HostAction as A, HostBoolAction as B, HostQuery as Q,
    PluginLifecycleHost, PluginLifecycleVmHost, StartInputs, VmOptU64, VmQuery as VQ,
    VmRoAction as VR,
};
use super::{drive_host, reap, restart_later, sync};
use crate::App;

/// [`LifeEffect::Start`]: plugin `i`'s stores, `.psbcpack` (on `wasm32`), lazy `psychoscript`
/// engine chunk, app half, and window half; then `Started` or `StartFailed`.
pub(super) fn start(host: &mut dyn PluginLifecycleHost, i: usize) {
    // Its first read has its saved value: its values come into memory first.
    let needs_store = host.plugin_summary(i).is_some_and(|s| s.has_stores)
        && !host.query(Q::StoreAnswersForAt(i));
    #[cfg(target_arch = "wasm32")]
    {
        let needs_pack = host.query(Q::NeedsPsbcPackAt(i));
        let engine_ready = host.run_bool(B::EnsureEngineReady);
        if needs_store || needs_pack || !engine_ready {
            let id = host.plugin_id(i).to_owned();
            let activation_gen = host.begin_psbc_load(&id);
            if !engine_ready {
                host.run(A::RequestEngineLoad);
            }
            if needs_store {
                host.load_store_wasm_async(id.clone(), activation_gen);
            }
            if needs_pack {
                host.ensure_psbc_loaded_async(id, activation_gen);
            }
            return;
        }
        host.run(A::StartLoadedIfReady(i));
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if needs_store {
            let id = host.plugin_id(i).to_owned();
            host.load_store_native_async(id);
            return;
        }
        // `tx: None` signals the initial `Life::Loading` wake so live windows without ready
        // bytecode route through `precompile::start_for_loading` + `on_native_loading_ready`.
        host.run(A::EnsureEngineAndStartLoaded { index: i, tx: None });
    }
}

/// Resumes native plugin startup once `stores::load` or a `!needs_store` off-thread precompile
/// (or its bounded wait timeout) has settled for plugin `id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn on_native_store_loaded(host: &mut dyn PluginLifecycleHost, id: &str, tx: &mut Tx) {
    let Some(i) = host.find_plugin_by(FindPlugin::Id(id)) else {
        return;
    };
    let Some(summary) = host.plugin_summary(i) else {
        return;
    };
    if !matches!(summary.life, PluginLifeKind::Loading) {
        return;
    }
    if host.query(Q::IsDisabled(id)) || sync::has_pending_teardown(id) {
        host.run(A::SetLifeDisabled(i));
        host.run_ro(R::ClearPrecompile(id));
        host.run(A::MarkLifecycleDirty);
        host.run(A::NotifyBrowserPluginChanged(id));
    } else if !summary.trust_allows {
        host.run(A::SetLifeAwaitingTrust(i));
        host.run_ro(R::ClearPrecompile(id));
        host.run(A::MarkLifecycleDirty);
    } else {
        host.run(A::EnsureEngineAndStartLoaded { index: i, tx: Some(tx) });
    }
    host.run_ro(R::TouchPlugins);
    tx.instant();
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
    sources: &Sources,
    embedded: bool,
    prev: Option<&Compiled>,
) -> Option<Compiled> {
    match (embedded, prev) {
        (true, Some(p)) => sources.compile_lazy_from(p).ok(),
        (true, None) => sources.compile_lazy().ok(),
        (false, Some(p)) => sources.compile_from(p).ok(),
        (false, None) => sources.compile().ok(),
    }
}

/// The first piece of a dormant built-in's start in idle time (`dormant::poll`): its app half,
/// when it has one that doesn't run yet and its values are in memory. True when it started it.
pub(in crate::plugin_host::runtime) fn start_app_half(
    host: &mut dyn PluginLifecycleHost,
    id: &str,
) -> bool {
    host.run_bool(B::StartAppHalfEngine(id))
}

fn start_app_half_host(host: &mut dyn PluginLifecycleVmHost, id: &str) -> bool {
    let Some(i) = host.find_plugin_by(FindPlugin::Id(id)) else {
        return false;
    };
    if !host.vm_query(VQ::CanStartAppHalf(i)) {
        return false;
    }
    let Some(entry) = host.plugin_app_entry(i) else {
        return false;
    };
    #[cfg(target_arch = "wasm32")]
    if host.query(Q::NeedsPsbcPackAt(i)) {
        return false;
    }
    if host.query(Q::AppHalfRuns(id)) || !host.query(Q::StoreAnswersFor(id)) {
        return false;
    }
    super::super::first_screen::migrate_pairing_keep_screen_active(host.as_lifecycle(), id);
    let StartInputs { manifest, origin, tier, precompiled, options, provenance } =
        host.clone_start_inputs(i, false);
    let (catalogs, sources, compiled) = host.resolve_app_half(id, &origin, precompiled, &entry);
    host.ensure_app_half(AppHalfEnsure {
        tier,
        manifest: &manifest,
        catalogs,
        origin: &origin,
        sources,
        compiled,
        options,
        provenance,
    });
    true
}

/// Both first-frame boot and the last macOS window can start a plugin before its window half.
fn start_deferred_app_half_host(host: &dyn PluginLifecycleVmHost, found: &Found, entry: &str) {
    let (catalogs, sources, compiled) =
        host.resolve_app_half(&found.manifest.id, &found.origin, None, entry);
    let options = Arc::new(found.options.clone().unwrap_or_else(|| Value::Object(Map::new())));
    host.ensure_app_half(AppHalfEnsure {
        tier: found.tier,
        manifest: &found.manifest,
        catalogs,
        origin: &found.origin,
        sources,
        compiled,
        options,
        provenance: found.provenance.clone(),
    });
}

/// [`start`] once plugin `i`'s values, `.psbcpack`, and the `psychoscript` engine are ready.
fn start_loaded_host(host: &mut dyn PluginLifecycleVmHost, i: usize) {
    let id = host.plugin_id(i).to_owned();
    if host.query(Q::IsDisabled(&id)) || sync::has_pending_teardown(&id) {
        host.run(A::SetLifeDisabled(i));
        #[cfg(not(target_arch = "wasm32"))]
        host.run_ro(R::ClearPrecompile(&id));
        host.run(A::MarkLifecycleDirty);
        #[cfg(not(target_arch = "wasm32"))]
        host.run(A::NotifyBrowserPluginChanged(&id));
        return;
    }
    if !host.plugin_summary(i).is_some_and(|s| s.trust_allows) {
        host.run(A::SetLifeAwaitingTrust(i));
        #[cfg(not(target_arch = "wasm32"))]
        host.run_ro(R::ClearPrecompile(&id));
        host.run(A::MarkLifecycleDirty);
        return;
    }
    super::super::first_screen::migrate_pairing_keep_screen_active(host.as_lifecycle(), &id);
    let StartInputs { manifest, origin, tier, precompiled, options, provenance } =
        host.clone_start_inputs(i, true);
    let folder = plugin_folder(&origin, &id);
    let (catalogs, sources, precompiled) =
        host.take_precompiled_for_start(&id, &origin, precompiled, &folder, &manifest.entry);
    host.set_half_catalogs_and_intern_icons(i, catalogs.clone(), &origin);
    let compiled = precompiled.or_else(|| {
        let prev = host.app_half_compiled_for(&id, &origin);
        compile_sources(&sources, matches!(origin, Origin::Embedded { .. }), prev.as_ref())
    });
    if let Some(entry) = &manifest.app {
        let already_running = {
            let ro: &dyn PluginLifecycleVmHost = &*host;
            compiled.as_ref().map_or_else(
                || ro.query(Q::AppHalfRuns(&id)),
                |c| ro.app_half_upgrade_compiled(&id, &origin, c),
            )
        };
        if !already_running {
            let app_compiled = compiled.as_ref().and_then(|c| c.with_entry(entry).ok());
            let app_sources = if app_compiled.is_some() {
                sources.clone().entry(entry)
            } else {
                host.origin_scripts(&id, &origin, &folder, entry)
            };
            host.ensure_app_half(AppHalfEnsure {
                tier,
                manifest: &manifest,
                catalogs,
                origin: &origin,
                sources: app_sources,
                compiled: app_compiled,
                options,
                provenance,
            });
        }
    }
    let spawned = host.spawn_plugin_script(i, &id, sources, compiled);
    let keep_vm = if spawned.err_message.is_none() && spawned.adopted { spawned.vm } else { None };
    reap::reap_vm_resources(host, i, &id, keep_vm);
    let event = match (spawned.err_message, spawned.adopted) {
        (None, true) => LifeEvent::Started(spawned.boxed),
        (error, _) => LifeEvent::StartFailed(
            Some(spawned.boxed),
            error.unwrap_or_else(|| "its setup contributed nothing".to_owned()),
        ),
    };
    drive_host(host.as_lifecycle_mut(), i, event);
    if let Some(started_vm) = keep_vm
        && host.vm_opt_u64(VmOptU64::ScriptVmId(i)) != Some(started_vm)
    {
        host.vm_run_ro(VR::WithdrawWindowStoreVm { id: &id, vm: started_vm });
    }
    if spawned.timed_out {
        restart_later(host.as_lifecycle_mut(), &id);
    }
    if host.plugin_summary(i).is_some_and(|s| s.life.is_running()) {
        host.run(A::DormantNoteStarted(i));
    }
    #[cfg(not(target_arch = "wasm32"))]
    host.run(A::NotifyBrowserPluginChanged(&id));
}

pub(in crate::plugin_host::runtime) fn start_app_half_impl(app: &mut App, id: &str) -> bool {
    start_app_half_host(app, id)
}

pub(in crate::plugin_host::runtime) fn start_deferred_app_half_impl(
    app: &App,
    found: &Found,
    entry: &str,
) {
    start_deferred_app_half_host(app, found, entry);
}

pub(in crate::plugin_host::runtime) fn start_loaded_impl(app: &mut App, i: usize) {
    start_loaded_host(app, i);
}
