//! Work that keeps a window or process-wide plugin half alive.

#![forbid(unsafe_code)]

use opencode_plugin_runtime::dormant::{Record, Wait};
use opencode_plugin_spec::ServerState;

use super::super::dormant::host::{
    ContribsTarget, DormancyAction, HostQuery, HostText, PluginDormancyHost, PluginLife,
    ReadMode, SettingsPage,
};

/// Whether server-source plugin `id` has remembered, currently listed, or pending servers.
pub(super) fn source_active(host: &dyn PluginDormancyHost, id: &str) -> bool {
    host.query(HostQuery::SourceRemembers(id))
        || host.server_sources_all().iter().any(|entry| entry.plugin == id)
        || host.query(HostQuery::SourceHasPending(id))
}

/// Whether plugin `id`'s source `source` registers a `cover` handler (live, asleep, or via `record`).
fn source_has_cover(
    host: &dyn PluginDormancyHost,
    id: &str,
    source: &str,
    record: Option<&Record>,
) -> bool {
    if host
        .find_plugin(id, ReadMode::Untracked)
        .is_some_and(|i| host.plugin_slot(i, ReadMode::Untracked).running())
    {
        return host.query(HostQuery::SourceHasLiveCover { id, source });
    }
    let asleep = host.asleep(ReadMode::Untracked);
    let rec = record.or_else(|| asleep.get(id).map(|a| &a.record));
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
pub fn route_on_non_ready_server_cover(
    host: &dyn PluginDormancyHost,
    id: &str,
    record: Option<&Record>,
) -> bool {
    let Some((owner, server_id)) =
        host.text(HostText::ActiveRouteServerKey).and_then(|k| k.split_once(':'))
    else {
        return false;
    };
    owner == id
        && host.server_sources_all().into_iter().any(|entry| {
            entry.plugin == id
                && entry.id == server_id
                && entry.state != ServerState::Ready
                && source_has_cover(host, id, &entry.source, record)
        })
}

/// Whether any server entry owned by plugin `id` is currently in a transitional `Starting` state.
fn source_starting(host: &dyn PluginDormancyHost, id: &str) -> bool {
    host.server_sources_all()
        .into_iter()
        .any(|entry| entry.plugin == id && entry.state == ServerState::Starting)
}

/// Whether plugin `id`'s process-wide `app_half` must stay running even if this window's private
/// `window_half` sleeps (another live window may share it, or it owns active server sources / I/O).
pub(super) fn app_half_busy(host: &dyn PluginDormancyHost, id: &str) -> bool {
    if host.query(HostQuery::AnyOtherLiveWindow) {
        return true;
    }
    let entries = host.app_half_entries(id);
    if entries.is_empty() {
        return false;
    }
    entries.into_iter().any(|flags| {
        flags.mcp_busy || flags.has_menubar || (flags.has_source && source_active(host, id))
    }) || host.query(HostQuery::AppHalfIoBusy(id))
}

/// When no sibling window remains, stops any running bundled `app_half` whose `window_half` is
/// not active in this window (kept alive earlier for a sibling window) and is no longer busy.
pub(super) fn reclaim_orphaned_app_halves(host: &mut dyn PluginDormancyHost) -> bool {
    if host.query(HostQuery::AnyOtherLiveWindow) {
        return false;
    }
    let candidates: Vec<_> = host
        .bundled_app_half_ids()
        .into_iter()
        .filter(|id| {
            !host.find_plugin(id, ReadMode::Untracked).is_some_and(|i| {
                matches!(
                    host.plugin_slot(i, ReadMode::Untracked).life,
                    PluginLife::Loading | PluginLife::Running | PluginLife::Reloading
                )
            })
        })
        .collect();
    let mut stopped = false;
    for id in candidates {
        if !app_half_busy(host, &id) {
            host.run(DormancyAction::StopAppHalf(&id));
            #[cfg(not(target_arch = "wasm32"))]
            {
                use std::io::Write as _;
                writeln!(std::io::stderr(), "plugins: {id} app half stops (orphaned)").ok();
            }
            stopped = true;
        }
    }
    stopped
}

/// Drops post-boot cached `Compiled` bytecode on running app halves whenever no queued boot plugin
/// or waking window half needs it; future window-half wakes compile on demand from `Sources`.
pub(super) fn evict_idle_app_half_compiled(host: &dyn PluginDormancyHost) -> bool {
    let asked = host.asked(ReadMode::Untracked).borrow();
    host.evict_app_half_compiled(&|id| {
        host.any_deferred(ReadMode::Untracked, &mut |f| f.id == id)
            || host.find_plugin(id, ReadMode::Untracked).is_some_and(|i| {
                matches!(
                    host.plugin_slot(i, ReadMode::Untracked).life,
                    PluginLife::Loading | PluginLife::Reloading
                )
            })
            || host.asleep(ReadMode::Untracked).get(id).is_some_and(|a| a.wait > Wait::FirstUse)
            || asked.iter().any(|(k, _)| k == id)
    }) > 0
}

/// Whether plugin `i`'s private `window_half` VM is doing something a stop would end.
pub(super) fn busy(host: &dyn PluginDormancyHost, i: usize, id: &str) -> bool {
    let has_server_sources = host.with_contribs(
        ContribsTarget::At(i),
        ReadMode::Untracked,
        &mut |c| !c.server_sources.is_empty(),
    );
    let source_busy = has_server_sources
        && if host.plugin_slot(i, ReadMode::Untracked).has_app_half_manifest {
            let on_servers_page = host.query(HostQuery::SettingsOpen)
                && matches!(host.active_settings_page(), Some(SettingsPage::Servers));
            (on_servers_page && source_active(host, id))
                || host.query(HostQuery::SourceAuthenticating(id))
                || route_on_non_ready_server_cover(host, id, None)
                || host.query(HostQuery::AppHalfInFlightAsync(id))
                || source_starting(host, id)
        } else {
            source_active(host, id)
        };
    host.query(HostQuery::WindowHalfIoBusy(i))
        || host.query(HostQuery::AudioBusy(id))
        || (id == "debug" && host.query(HostQuery::MemoryLogActive))
        || host.query(HostQuery::HasNativeBrowserTabs(id))
        || host.query(HostQuery::DialogOwnedBy(id))
        || host.query(HostQuery::OverlayOwnedBy(id))
        || host.query(HostQuery::AuxWindowOpenFor(id))
        || host.query(HostQuery::InspectorOpenFor(id))
        || host.query(HostQuery::McpToolsBusy(i))
        || source_busy
        || host.query(HostQuery::WindowContractBusy { index: i, id })
        || host.query(HostQuery::HasEmbeds(id))
        || host.query(HostQuery::PromptDialogOpen)
        || host.query(HostQuery::HasPendingRequest(id))
        || usage_badge_visible(host, id)
        || host.query(HostQuery::ThemeOwnedBy(id))
}

/// Whether plugin `id` must stay awake for model-picker badges or OpenCode Go usage.
fn usage_badge_visible(host: &dyn PluginDormancyHost, id: &str) -> bool {
    host.query(HostQuery::HasUsageBadge(id)) && host.query(HostQuery::ModelPickerOpen)
}
