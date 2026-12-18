//! Work that keeps a window or process-wide plugin half alive.

use opencode_plugin_runtime::dormant::{Record, Wait};

use super::super::{app_half, plugin};
use crate::App;
use crate::plugin_host::{Life, Overlay, Tier};

/// Whether server-source plugin `id` has remembered, currently listed, or pending servers.
pub(in super::super) fn source_active(id: &str) -> bool {
    crate::plugin_host::server_sources::remembers(id)
        || crate::plugin_host::server_sources::all().iter().any(|(p, _, _)| p == id)
        || crate::plugin_host::server_sources::pending_sources().iter().any(|(p, _)| p == id)
}

/// Whether plugin `id`'s source `source` registers a `cover` handler (live, asleep, or via `record`).
fn source_has_cover(app: &App, id: &str, source: &str, record: Option<&Record>) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    if let Some(p) = plugins.find(id).map(|i| &plugins.list[i]) && p.running() {
        return p.half.contribs.borrow().server_sources.iter().any(|c| c.spec.id == source && c.f("cover").is_some());
    }
    let rec = record.or_else(|| plugins.dormant.asleep.get(id).map(|a| &a.record));
    rec.and_then(|r| r.window.get("server_sources")).is_some_and(|es| {
        es.iter().any(|e| {
            e.key.strip_prefix(id).and_then(|r| r.strip_prefix('.')) == Some(source)
                && e.fns.iter().any(|f| f == "cover")
        })
    })
}

/// Whether the active route (`Route::Session` / `Route::Draft`) is currently viewing a non-`Ready`
/// server owned by plugin `id` whose source registers a `cover` renderer (keeping the cover and
/// its per-visit `offered` state live without waking or pinning cover-less plugins such as `wsl`).
pub(in super::super) fn route_on_non_ready_server_cover(app: &App, id: &str, record: Option<&Record>) -> bool {
    let server_key = match rune::Tracked::untracked(&app.route) {
        crate::Route::Session { server, .. } => Some(server.as_str()),
        crate::Route::Draft(tab_id) => {
            rune::Tracked::untracked(&app.tabs).iter().find(|t| t.id == *tab_id).map(|t| t.server.as_str())
        }
        crate::Route::Home | crate::Route::Automations => None,
    };
    let Some((owner, server_id)) = server_key.and_then(|k| k.split_once(':')) else {
        return false;
    };
    owner == id
        && crate::plugin_host::server_sources::all().into_iter().any(|(plugin, _, rec)| {
            plugin == id
                && rec.id == server_id
                && rec.state != opencode_plugin_spec::ServerState::Ready
                && source_has_cover(app, id, &rec.source, record)
        })
}

/// Whether any server entry owned by plugin `id` is currently in a transitional `Starting` state.
fn source_starting(id: &str) -> bool {
    crate::plugin_host::server_sources::all()
        .into_iter()
        .any(|(plugin, _, rec)| plugin == id && rec.state == opencode_plugin_spec::ServerState::Starting)
}

fn any_app_half(id: &str, mut pred: impl FnMut(&app_half::AppHalf) -> bool) -> bool {
    app_half::each(|a| (&*a.half.id == id).then(|| pred(a))).into_iter().any(|b| b)
}

fn half_io_busy(half: &plugin::Half) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let native_busy = half.procs.is_busy() || !half.held.borrow().is_empty();
    #[cfg(target_arch = "wasm32")]
    let native_busy = false;
    native_busy || half.sockets.is_busy() || half.watchers.is_busy() || half.has_in_flight_async()
}

fn mcp_tools_busy(plugins: &crate::plugin_host::PluginHost, half: &plugin::Half) -> bool {
    let calls = plugins.mcp_calls.borrow();
    if calls.is_empty() {
        return false;
    }
    let c = half.contribs.borrow();
    calls.values().any(|(call, _)| c.mcp_tools.iter().any(|t| t.spec.name == call.name))
}

/// Whether plugin `id`'s process-wide `app_half` must stay running even if this window's private
/// `window_half` sleeps (another live window may share it, or it owns active server sources / I/O).
pub(super) fn app_half_busy(app: &App, id: &str) -> bool {
    if app.any_other_live_window() {
        return true;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    any_app_half(id, |a| {
        let c = a.half.contribs.borrow();
        let has_source = !c.server_sources.is_empty();
        // Keep macOS app-half menubar owners (e.g. `updater`'s Check for Updates…) alive so
        // zero-window app menus stay intact even while the window half sleeps.
        #[cfg(target_os = "macos")]
        let has_menubar = !c.menubar_items.is_empty();
        #[cfg(not(target_os = "macos"))]
        let has_menubar = false;
        drop(c);
        mcp_tools_busy(plugins, &a.half)
            || has_menubar
            || (has_source && source_active(id))
            || half_io_busy(&a.half)
    })
}

/// When no sibling window remains, stops any running bundled `app_half` whose `window_half` is
/// not active in this window (kept alive earlier for a sibling window) and is no longer busy.
pub(super) fn reclaim_orphaned_app_halves(app: &App) -> bool {
    if app.any_other_live_window() {
        return false;
    }
    let plugins = rune::Tracked::untracked(&app.plugins);
    // `Rc<str>` refcount bumps instead of one `String` copy per orphan candidate.
    let candidates: Vec<std::rc::Rc<str>> = app_half::each(|a| {
        if a.half.tier != Tier::Bundled {
            return None;
        }
        let id = &*a.half.id;
        let active_in_window = plugins.find(id).is_some_and(|i| {
            matches!(plugins.list[i].life, Life::Loading | Life::Running(_) | Life::Reloading(_))
        });
        (!active_in_window).then(|| a.half.id.clone())
    });
    let mut stopped = false;
    for id in candidates {
        if !app_half_busy(app, &id) {
            app_half::stop(&id);
            eprintln!("plugins: {id} app half stops (orphaned)");
            stopped = true;
        }
    }
    stopped
}

/// Drops post-boot cached `Compiled` bytecode on running app halves whenever no queued boot plugin
/// or waking window half needs it; future window-half wakes compile on demand from `Sources`.
pub(super) fn evict_idle_app_half_compiled(app: &App) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let asked = plugins.dormant.asked.borrow();
    app_half::evict_compiled(|id| {
        plugins.boot.later().iter().any(|f| f.manifest.id == id)
            || plugins
                .find(id)
                .is_some_and(|i| matches!(plugins.list[i].life, Life::Loading | Life::Reloading(_)))
            || plugins
                .dormant
                .asleep
                .get(id)
                .is_some_and(|a| a.wait > Wait::FirstUse)
            || asked.iter().any(|(k, _)| k == id)
    }) > 0
}

/// Whether plugin `i`'s private `window_half` VM is doing something a stop would end.
pub(super) fn busy(app: &App, i: usize, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let half = &plugins.list[i].half;
    let slots = &app.kernel.slots;
    let overlay = matches!(
        &plugins.overlay,
        Overlay::Popover { plugin, .. } | Overlay::PillMenu { plugin, .. } if &**plugin == id
    );
    let aux_open = slots
        .try_untracked(&crate::plugin_host::aux_windows::AUX_MANAGER)
        .is_some_and(|m| m.entries.iter().any(|((p, _), e)| &**p == id && e.phase.is_open()));
    let inspector_open = slots
        .try_untracked(&crate::plugin_host::ui::inspector::PLUGIN_INSPECTOR)
        .is_some_and(|s| {
            matches!(
                &s.state,
                crate::plugin_host::ui::inspector::InspectorState::Open(sess) if sess.plugin_id == id
            )
        });
    // `server_sources::call` and `surfaces::server_cover` wake dormant window halves on demand, so
    // a dual-half server-source plugin's window half stays awake only while Settings › Servers is
    // open, the active route views a non-`Ready` server with a `cover` renderer, `app_half` has
    // transient async work (not long-lived `Process.Spawn` tunnels/sidecars), or any entry is
    // `Starting`. Window-only server-source plugins stay pinned whenever `source_active(id)`.
    let on_servers_page = app.settings_open()
        && app
            .kernel
            .slots
            .try_untracked(&crate::settings::SETTINGS_PAGES)
            .is_some_and(|st| matches!(st.page, crate::settings::pages::Page::Servers));
    let source_busy = !half.contribs.borrow().server_sources.is_empty()
        && if plugins.list[i].manifest.app.is_some() {
            (on_servers_page && source_active(id))
                || crate::plugin_host::servers::authenticating_plugin(id)
                || route_on_non_ready_server_cover(app, id, None)
                || any_app_half(id, |a| a.half.has_in_flight_async())
                || source_starting(id)
        } else {
            source_active(id)
        };
    // `Kind::Window` contracts and registries are scoped per window, so sibling windows never
    // depend on this VM. Keep it awake only while another running plugin in the same window
    // actively consumes a contract or registry entry owned by `vm` in this window's scope.
    let window_contract_busy = half.adopted_vm.get().is_some_and(|vm| {
        let scope = crate::plugin_host::services::store::window_scope(app);
        crate::plugin_host::services::store::any_contract_owned_in_scope(
            id,
            plugin::Kind::Window,
            scope,
            vm,
            |is_registry, contract_id| {
                plugins.list.iter().enumerate().any(|(j, other)| {
                    if j == i || !other.running() {
                        return false;
                    }
                    let read_hit = other.half.reads.try_borrow().is_ok_and(|reads| {
                        reads.values().flatten().any(|dep| match dep {
                            crate::plugin_host::cx::Dep::Contract(c) => {
                                !is_registry && c == contract_id
                            }
                            crate::plugin_host::cx::Dep::Registry(r) => {
                                is_registry && r == contract_id
                            }
                            _ => false,
                        })
                    });
                    read_hit
                        || other.half.adopted_vm.get().is_some_and(|other_vm| {
                            other.half.signals.try_borrow().is_ok_and(|signals| {
                                signals.get(&other_vm).is_some_and(|sigs| {
                                    sigs.keys().any(|name| {
                                        let rest = if is_registry {
                                            name.strip_prefix("Contracts.Registry.")
                                        } else if name.starts_with("Contracts.Registry.") {
                                            None
                                        } else {
                                            name.strip_prefix("Contracts.")
                                        };
                                        rest.and_then(|s| s.strip_suffix(".Changed"))
                                            == Some(contract_id)
                                    })
                                })
                            })
                        })
                })
            },
        )
    });
    half_io_busy(half)
        || plugins.shared.audio.borrow().is_busy_for(id)
        || (id == "debug" && crate::plugin_host::services::diag::memory_log_active())
        || has_native_browser_tabs(app, id)
        || plugins.dialog.as_ref().is_some_and(|d| &*d.plugin == id)
        || overlay
        || aux_open
        || inspector_open
        || mcp_tools_busy(plugins, half)
        || source_busy
        || window_contract_busy
        || crate::plugin_host::native::embeds::has_any(app, id)
        || crate::plugin_host::ui::prompt_dialog::is_open(app)
        || plugins.pending_requests.borrow().iter().any(|(p, _)| &**p == id)
        || usage_badge_visible(app, id)
        || app.settings.theme.strip_prefix(id).is_some_and(|r| r.starts_with(':'))
}

/// Whether plugin `id` must stay awake for model-picker badges or OpenCode Go usage.
/// Workspace-scoped `model_badges` and `go_usage` survive `LifeEvent::Sleep`, so `usage` sleeps
/// once the Model Picker closes and wakes on `Composer.PickerChanged` or
/// `session.execution.succeeded` (where startup `ensureLimitsForActiveModel()` refreshes Console
/// models and catch-up `session.execution.succeeded` refreshes Go-only models).
fn usage_badge_visible(app: &App, id: &str) -> bool {
    let plugins = rune::Tracked::untracked(&app.plugins);
    let has_any = plugins.model_badges.get(id).is_some_and(|(_, m)| !m.is_empty())
        || plugins.go_usage.contains_key(id);
    has_any && app.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model)
}

fn has_native_browser_tabs(app: &App, id: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    {
        id == crate::surfaces::browser::PLUGIN
            && !rune::Tracked::untracked(&app.workspace_panes.browser).host.tabs().is_empty()
    }
    #[cfg(target_arch = "wasm32")]
    {
        let _ = (app, id);
        false
    }
}
