//! Desktop-only host adapter implementing [`PluginBootHost`] for [`App`], owning
//! [`PLUGIN_ROOT_WATCHER`], encapsulating deferred window-thread `deliver` callbacks, and
//! preserving every concrete `App` entrypoint for `plugin_host::runtime::boot`.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod headless;

use std::cell::RefCell;
#[cfg(not(target_arch = "wasm32"))]
use std::path::PathBuf;
use std::sync::Arc;
#[cfg(target_arch = "wasm32")]
use std::time::Duration;

use opencode_feature_plugin_boot::core;
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_plugin_boot::deferred::BootSliceQueue;
use opencode_feature_plugin_boot::deferred;
use opencode_feature_plugin_boot::host::{
    AdoptedPlugin, AppHalfStamp, BoolAction, BootAction, FirstScreenPlan, FolderScan, FoundQuery,
    HostQuery, PluginBootHost, PluginEntry, PluginLifeKind, PluginVisit, ReadMode, StringListQuery,
    TextQuery,
};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_plugin_boot::host::{CompileHooks, CompileJob, FolderScanFilter};
#[cfg(target_arch = "wasm32")]
use opencode_feature_plugin_boot::page_later::{PageLaterEffect, PageLaterEvent};
#[cfg(not(target_arch = "wasm32"))]
use opencode_feature_plugin_boot::watch_core;
use opencode_feature_plugin_boot::watch_core::PluginRootWatcher;
use opencode_plugin_runtime::boot::Boot;
use opencode_plugin_runtime::capabilities::CapabilitySet;
#[cfg(target_arch = "wasm32")]
use opencode_plugin_runtime::dormant::RecordsEvent;
use opencode_plugin_runtime::dormant::{Record, Wait, Why};
use opencode_plugin_runtime::machines::LifeEvent;
use opencode_plugin_runtime::sources::{Found, Origin, Tier};
use opencode_plugin_spec::PanelMobileKind;
#[cfg(not(target_arch = "wasm32"))]
use rune::Waker;
use rune::{Tracked, Tx};

#[cfg(target_arch = "wasm32")]
use super::super::psbc_web;
use super::super::{
    app_half, dormant, dormant_sweep, engine, event_wakes, first_screen, hot, lifecycle, plugin,
    poll_state, sources,
};
use crate::App;
#[cfg(target_arch = "wasm32")]
use crate::plugin_host::ui::inspector::{InspectorState, PLUGIN_INSPECTOR};
use crate::plugin_host::{
    Half, Hot, Life, Plugin, PluginHost, SurfaceScope, contrib, drive, scope_epoch, servers,
    services, stores, tasks, window_slots_epoch,
};

/// Kernel state slot for parent plugin-root directory watching (zero `struct App` fields).
pub(crate) static PLUGIN_ROOT_WATCHER: opencode_kernel::Slot<PluginRootWatcher> =
    opencode_kernel::Slot::new();
#[cfg(not(target_arch = "wasm32"))]
static BOOT_SLICE: opencode_kernel::Slot<BootSliceQueue> = opencode_kernel::Slot::new_untracked_mut();

/// Approximate heap bytes retained by [`PLUGIN_ROOT_WATCHER`] (`0` on `wasm32`).
#[cfg(feature = "perf-monitor")]
pub(crate) fn watch_estimated_bytes(app: &App) -> usize {
    #[cfg(target_arch = "wasm32")]
    {
        let _ = app;
        0
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        app.kernel
            .slots
            .try_untracked(&PLUGIN_ROOT_WATCHER)
            .map_or(0, PluginRootWatcher::estimated_bytes)
    }
}

pub(in crate::plugin_host::runtime) type SaveRecordCallback =
    Box<dyn FnOnce(&mut App, &mut Tx, Result<(), String>) + Send>;

/// Writes plugin `id`'s record (its off switch and the files it's trusted for) as the window holds
/// it, in one durable commit; `then` gets how it went, on this window's thread.
pub(in crate::plugin_host::runtime) fn save_record(
    app: &App,
    id: &str,
    then: Option<SaveRecordCallback>,
) {
    let key = app.plugins.record_key(id).into_owned();
    let record = opencode_storage::PluginRecord {
        enabled: app.plugins.disabled.contains(key.as_str()).then_some(false),
        trusted: app.plugins.trusted.get(key.as_str()).cloned(),
    };
    let (deliver, who) = (app.deliverer(), key.clone());
    let line = format!(
        "{} enabled={} trusted={}",
        who,
        record.enabled.is_none(),
        record
            .trusted
            .as_deref()
            .map_or("none", |h| &h[..h.floor_char_boundary(12)])
    );
    eprintln!("plugins: record saving: {line}");
    crate::storage::plugin_record(
        &key,
        record,
        Box::new(move |result| {
            let result = result.map_err(|e| e.0);
            // Proof runs kill the app around this line: it says the record is on disk.
            match &result {
                Ok(()) => eprintln!("plugins: record saved: {line}"),
                Err(e) => eprintln!("plugins: record not saved: {line}: {e}"),
            }
            if let Some(then) = then {
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                    then(app, tx, result)
                }));
            }
        }),
    );
}

/// Whether built-in `id` has window-half work of its own to do from launch without a use (the
/// updater's What's New check on a new version). Pairing's `Power.KeepAwake` lives in `app.js`
/// and boots `app_half`-only via `first_screen`.
pub(in crate::plugin_host::runtime) fn background(id: &str) -> bool {
    id == "updater" && crate::updater::needs_whats_new()
}

fn plugins(app: &App, mode: ReadMode) -> &PluginHost {
    match mode {
        ReadMode::Tracked => &app.plugins,
        ReadMode::Untracked => &**Tracked::untracked(&app.plugins),
    }
}

fn plugin_entry_of(index: usize, p: &Plugin) -> PluginEntry {
    let kind = match &p.life {
        Life::Loading => PluginLifeKind::Loading,
        Life::Dormant => PluginLifeKind::Dormant,
        Life::Errored { script: None, .. } => PluginLifeKind::ErroredNoScript,
        Life::Refused(_) => PluginLifeKind::Refused,
        _ => PluginLifeKind::Other,
    };
    PluginEntry {
        index,
        tier: p.tier,
        running: p.running(),
        listed: p.life.listed(),
        kind,
    }
}

/// Narrow view for destination `session` (checking both `Active` and unexpired `Pending` before
/// `*app.route` commits, so `wake_for_route` never reads the previous session's view).
fn narrow_view_for_session<'a>(app: &'a App, session: &str) -> &'a str {
    use crate::narrow::machine::{CONVERSATION, View};
    let active = app.checkout.active_untracked();
    let same = |srv: &str| {
        srv == active.as_str()
            || crate::servers::runtime::same_peer_key(
                &opencode_kit::servers::ServerKey::new(srv),
                active,
            )
    };
    match &app.layout.narrow.view {
        View::Active {
            server,
            session: s,
            view,
        } if same(server) && s.as_str() == session => view.as_str(),
        View::Pending {
            server,
            session: s,
            view,
            due_at,
        } if same(server) && s.as_str() == session && *app.clock < *due_at => view.as_str(),
        _ => CONVERSATION,
    }
}

/// Plugin ids owning tabs currently visible on `session` (the destination narrow-view tab on
/// narrow windows, or visible side/split/bottom pane tabs on desktop) plus matching `FileViewer`
/// plugins for visible `file://` tabs.
fn visible_session_tab_plugins(app: &App, session: &str) -> Vec<String> {
    let mut tab_plugins: Vec<String> = Vec::new();
    let mut file_instances: Vec<String> = Vec::new();
    let mut push_tab = |owner: &str, inst: &str| {
        if !tab_plugins.iter().any(|p| p == owner) {
            tab_plugins.push(owner.to_owned());
        }
        if owner == "file" {
            file_instances.push(inst.to_owned());
        }
    };
    if app.narrow() {
        let view = narrow_view_for_session(app, session);
        if let Some((owner, inst)) = crate::panels::tabs::split_panel_key(view) {
            push_tab(owner, inst);
        }
    } else {
        for (owner, inst) in first_screen::shown_panel_tabs(app, session) {
            push_tab(owner, inst);
        }
    }
    if !file_instances.is_empty() {
        let refs: Vec<&str> = file_instances.iter().map(String::as_str).collect();
        event_wakes::collect_file_viewers(app, &refs, &mut tab_plugins);
    }
    tab_plugins
}

/// Snapshot of window-visible plugin surfaces across `start_deferred_app_half`.
fn app_half_visible_stamp(app: &App) -> AppHalfStamp {
    let plugins = Tracked::untracked(&app.plugins);
    let server_ui_open = app.settings_open()
        || crate::servers::dialog::is_open(app)
        || !matches!(Tracked::untracked(&app.route), crate::Route::Session { .. });
    AppHalfStamp {
        window_slots: window_slots_epoch(),
        titlebar: scope_epoch(SurfaceScope::Titlebar),
        server_contrib: if server_ui_open { contrib::epoch() } else { 0 },
        pending_requests: plugins.pending_requests.borrow().len(),
        dialog_open: plugins.dialog_open(),
        overlay_open: plugins.overlay.is_open(),
        asked: plugins.asked.get(),
    }
}

/// Whether a bundled plugin that just went straight back to sleep (or was not listed) left every
/// currently visible window surface untouched.
fn slept_plugin_is_quiet(app: &App, id: &str) -> bool {
    let plugins = Tracked::untracked(&app.plugins);
    if app.settings_open()
        || plugins.asked.get()
        || plugins.dialog_open()
        || plugins.overlay.is_open()
        || !plugins.pending_requests.borrow().is_empty()
    {
        return false;
    }
    let Some(i) = plugins.find(id) else {
        return true;
    };
    let c = plugins.list[i].half.contribs.borrow();
    let server_ui_open = crate::servers::dialog::is_open(app)
        || !matches!(Tracked::untracked(&app.route), crate::Route::Session { .. });
    c.code_block_actions.is_empty() && (c.server_sources.is_empty() || !server_ui_open)
}

/// Whether a `wasm32` plugin that just entered `Life::Loading` (before `sleep_recorded` can
/// inspect it) left every visible surface untouched.
#[cfg(target_arch = "wasm32")]
fn loading_plugin_is_quiet(app: &App, id: &str) -> bool {
    let slots = &app.kernel.slots;
    if crate::flag("--plugins-eager")
        || crate::headless()
        || background(id)
        || !Tracked::untracked(&app.plugins).events.borrow().is_empty()
        || slots
            .try_untracked(&crate::switcher::SWITCHER)
            .is_some_and(|s| s.is_open())
        || slots
            .try_untracked(&crate::suggestions::SUGGEST)
            .is_some_and(|s| s.state.is_open())
        || slots
            .try_untracked(&PLUGIN_INSPECTOR)
            .is_some_and(|s| matches!(s.state, InspectorState::Open(_)))
        || app.composer_ext.pickers.open().is_some()
    {
        return false;
    }
    slept_plugin_is_quiet(app, id)
}

#[cfg(not(target_arch = "wasm32"))]
fn prepare_compile_job(id: &str, origin: &Origin, entry: &str) -> CompileJob {
    let folder = lifecycle::plugin_folder(origin, id);
    let sources = super::super::precompile::origin_scripts(id, origin, &folder, entry);
    let prev = app_half::compiled_for(id, origin);
    let embedded = matches!(origin, Origin::Embedded { .. });
    CompileJob {
        sources,
        prev,
        embedded,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn tag_compile_thread() {
    procwatch::alloc::tag_thread("desktop.plugins");
}

fn commit_adopted(app: &mut App, adopted: AdoptedPlugin) {
    let AdoptedPlugin {
        found,
        trust,
        precompiled,
        replaces,
        first,
        record,
    } = adopted;
    let id = found.manifest.id.clone();
    let caps = CapabilitySet::from_manifest(&found.manifest, found.tier);
    let opts = Arc::new(
        found
            .options
            .unwrap_or_else(|| serde_json::Value::Object(Default::default())),
    );
    let plugin = Plugin {
        manifest: found.manifest,
        origin: found.origin,
        tier: found.tier,
        life: Life::Discovered,
        trust,
        hot: Hot::Idle,
        half: Half::new(
            &id,
            plugin::Kind::Window,
            found.tier,
            caps,
            opts,
            found.provenance,
            found.server.map(Arc::from),
        ),
        precompiled,
    };
    let i = match replaces {
        Some(i) => {
            #[cfg(target_arch = "wasm32")]
            psbc_web::cancel_loading(app, &id, "plugin replaced");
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
        (LifeEvent::Load, Some(record)) => {
            let bg = id == "updater" && crate::updater::settle_whats_new();
            dormant::doze(app, i, record, bg);
        }
        (first, _) => drive(app, i, first),
    }
}

impl PluginBootHost for App {
    fn boot(&self, mode: ReadMode) -> &Boot {
        &plugins(self, mode).boot
    }

    fn boot_mut(&mut self) -> &mut Boot {
        &mut self.plugins.boot
    }

    fn query(&self, query: HostQuery<'_>) -> bool {
        match query {
            HostQuery::NoPlugins => crate::flag("--no-plugins"),
            HostQuery::PluginsEager => crate::flag("--plugins-eager"),
            HostQuery::PluginIndex => crate::flag("--plugin-index"),
            HostQuery::HotEnabled => {
                crate::flag("--plugin-hot") || (cfg!(debug_assertions) && !crate::headless())
            }
            HostQuery::Headless => crate::headless(),
            HostQuery::Realtime => crate::realtime(),
            #[cfg(not(target_arch = "wasm32"))] HostQuery::CanPlanHeadless => headless::can_plan(self),
            HostQuery::Narrow => self.narrow(),
            HostQuery::SettingsOpen => self.settings_open(),
            HostQuery::SwitcherOpen => self.kernel.slots.get(&crate::switcher::SWITCHER).is_open(),
            #[cfg(not(target_arch = "wasm32"))] HostQuery::AnyPickerOpen => self.composer_ext.pickers.open().is_some(),
            HostQuery::HasTerminalTab => self
                .kernel
                .slots
                .get(&crate::panels::SIDE)
                .sessions
                .values()
                .any(|st| {
                    st.tab_state
                        .tabs
                        .all
                        .iter()
                        .any(|k| k.starts_with("terminal:"))
                }),
            HostQuery::DebugBarShown => first_screen::debug_bar_shown(),
            HostQuery::StoresAnswerAll => stores::answers(),
            HostQuery::StorageReady => crate::storage::is_ready(),
            HostQuery::WantPills => dormant::want_pills(self),
            HostQuery::EngineReady => engine::ready(self).is_some(),
            #[cfg(target_arch = "wasm32")]
            HostQuery::EngineFailed => engine::is_failed(self),
            #[cfg(target_arch = "wasm32")]
            HostQuery::AnyPaneOpen => self.side_open() || self.bottom_open(),
            #[cfg(target_arch = "wasm32")]
            HostQuery::PageInteractive => {
                crate::tick::is_resize_dragging(self) || crate::tick::is_scroll_or_drag_active()
            }
            #[cfg(target_arch = "wasm32")]
            HostQuery::TranscriptLoading => {
                !crate::reconnect::down(self)
                    && Tracked::untracked(&self.opening)
                        .as_ref()
                        .is_some_and(|o| !o.received() && o.error().is_none())
            }
            HostQuery::ActiveSessionShowsLaunchers => self
                .active_session_id()
                .is_some_and(|s| dormant::shows_launchers(self, s)),
            HostQuery::RunsHere(m) => {
                opencode_plugin_runtime::boot::runs_here(m, services::app::channel())
            }
            HostQuery::IsBuiltinId(id) => sources::builtin_ids().any(|b| b == id),
            HostQuery::IsDisabled { id, mode } => plugins(self, mode).disabled.contains(id),
            HostQuery::BuiltinHasAnyContribution { id, kinds } => {
                let contrib_kinds = sources::contributions(id);
                kinds.iter().any(|k| contrib_kinds.contains(k))
            }
            HostQuery::BuiltinHasSignal { id, signal } => sources::signals(id).contains(&signal),
            HostQuery::HasListedCommand(id) => {
                Tracked::untracked(&self.plugins).listed().any(|(_, p)| {
                    p.half
                        .contribs
                        .borrow()
                        .commands
                        .iter()
                        .any(|c| c.key == id)
                })
            }
            HostQuery::HasKernelCommand(id) => self.kernel.commands.get(id).is_some(),
            HostQuery::HasListedMenuItem(key) => {
                Tracked::untracked(&self.plugins).listed().any(|(_, p)| {
                    p.half
                        .contribs
                        .borrow()
                        .menu_items
                        .iter()
                        .any(|c| c.key == key)
                })
            }
            HostQuery::HasListedMcpTool(tool_name) => {
                Tracked::untracked(&self.plugins).listed().any(|(_, p)| {
                    p.half
                        .contribs
                        .borrow()
                        .mcp_tools
                        .iter()
                        .any(|t| t.spec.name == tool_name)
                })
            }
            HostQuery::HasListedMobileMore => {
                Tracked::untracked(&self.plugins).listed().any(|(_, p)| {
                    p.half.contribs.borrow().panels.iter().any(|c| {
                        c.spec
                            .mobile
                            .as_ref()
                            .is_some_and(|m| m.kind != PanelMobileKind::Tab)
                    })
                })
            }
            #[cfg(target_arch = "wasm32")]
            HostQuery::HasCommandOverride(cmd) => crate::keymap::overrides::command(cmd).is_some(),
            HostQuery::IsLazyStoreNamespace(id) => {
                opencode_storage::is_lazy_plugin_namespace(&opencode_storage::plugin_namespace(id))
            }
            HostQuery::AppHalfRuns(id) => app_half::runs(id),
            HostQuery::StoreAnswersFor(id) => stores::answers_for(&self.plugins.record_key(id)),
            HostQuery::ShowsLaunchers(session) => dormant::shows_launchers(self, session),
            HostQuery::IsSleptQuiet(id) => slept_plugin_is_quiet(self, id),
            #[cfg(target_arch = "wasm32")]
            HostQuery::IsLoadingQuiet(id) => loading_plugin_is_quiet(self, id),
            #[cfg(not(target_arch = "wasm32"))]
            HostQuery::PluginDirMatches { index, dir } => {
                self.plugins.list[index].origin.dir() == dir
            }
            HostQuery::IsTrustDeferred {
                id,
                tier,
                dir,
                hash,
            } => lifecycle::sync::is_trust_deferred(id, tier, dir, hash),
        }
    }

    fn text(&self, query: TextQuery<'_>) -> Option<&str> {
        match query {
            TextQuery::TrustedHash { id, mode } => {
                plugins(self, mode).trusted.get(id).map(String::as_str)
            }
            TextQuery::ActiveSessionId => self.active_session_id(),
            TextQuery::ActiveNarrowPanelOwner => {
                crate::panels::tabs::split_panel_key(self.narrow_view()).map(|(p, _)| p)
            }
        }
    }

    fn plugin_entry(&self, id: &str, mode: ReadMode) -> Option<PluginEntry> {
        let host = plugins(self, mode);
        host.find(id).map(|i| plugin_entry_of(i, &host.list[i]))
    }

    fn visit_plugins(&self, visit: &mut dyn FnMut(PluginVisit<'_>)) {
        for p in &self.plugins.list {
            visit(PluginVisit {
                id: &p.manifest.id,
                tier: p.tier,
                refused: matches!(p.life, Life::Refused(_)),
                has_stores: !p.manifest.stores.is_empty(),
                dir: p.origin.dir(),
            });
        }
    }

    fn asked_untracked(&self) -> &RefCell<Vec<(String, Wait)>> {
        &Tracked::untracked(&self.plugins).dormant.asked
    }

    fn load_found(&self, query: FoundQuery<'_>) -> Vec<Found> {
        match query {
            FoundQuery::Builtins => sources::builtins(),
            FoundQuery::BuiltinById(id) => sources::builtin_by_id(id).into_iter().collect(),
            FoundQuery::FoldersSync => sources::folders(),
        }
    }

    fn string_list(&self, query: StringListQuery<'_>) -> Vec<String> {
        match query {
            StringListQuery::VisibleTabPlugins(session) => {
                visible_session_tab_plugins(self, session)
            }
            StringListQuery::MatchingCommandOverrides { ev, tx } => {
                crate::keymap::overrides::commands()
                    .into_iter()
                    .filter(|(_, k)| k.matches_tx(ev, tx))
                    .map(|(id, _)| id)
                    .collect()
            }
            StringListQuery::DormantRouteSlots => first_screen::dormant_route_slots(self),
            #[cfg(not(target_arch = "wasm32"))] StringListQuery::DormantAppHalves => first_screen::dormant_app_half_ids(self),
        }
    }

    fn app_half_visible_stamp(&self) -> AppHalfStamp {
        app_half_visible_stamp(self)
    }

    fn plan_first_screen(&self, builtins: &[Found]) -> FirstScreenPlan {
        let first_screen::Plan { full, app_only } = first_screen::plan(self, builtins);
        let plan = FirstScreenPlan { full, app_only };
        #[cfg(not(target_arch = "wasm32"))]
        if crate::headless() { return headless::extend_loaded_code_blocks(self, builtins, plan); }
        plan
    }

    fn take_dormant_record(&mut self, id: &str, origin: &Origin, tier: Tier) -> Option<Record> {
        let hash = sources::files_hash(id, origin, tier)?;
        self.plugins.dormant.record(id, &hash)
    }

    fn start_deferred_app_half(&self, found: &Found, entry: &str) {
        start_deferred_app_half(self, found, entry);
    }

    fn run(&mut self, action: BootAction<'_>) {
        match action {
            BootAction::SyncWakerFromWindow => {
                if self.plugins.waker.is_none()
                    && let Some(w) = (*self.waker).clone()
                {
                    let _ = self.plugins.set_waker(w);
                }
            }
            BootAction::InstallWaker(waker) => {
                let host = &mut self.plugins;
                let media = host.set_waker(waker);
                host.shared.images.borrow_mut().start(media.clone());
                host.shared.videos.borrow_mut().start(media.clone());
                host.shared.audio.borrow_mut().start(media);
            }
            BootAction::BeginStores => stores::begin(),
            BootAction::JoinStorageForHeadless => crate::storage::join_for_headless(),
            #[cfg(not(target_arch = "wasm32"))]
            BootAction::InitProcessResolver => services::process::init_resolver(),
            BootAction::ReadOwnVersion => servers::read_own_version(self),
            BootAction::EnsureDormantRead => self.plugins.dormant.ensure_read(),
            BootAction::BootAppHalves(app_only) => first_screen::boot_app_halves(self, app_only),
            BootAction::StartDormantAppHalves => first_screen::start_dormant_app_halves(self),
            #[cfg(not(target_arch = "wasm32"))] BootAction::PrecompileDormant(id) => super::super::precompile::start(self, id, rune::time::now()),
            BootAction::WakeSettings => {
                let _ = dormant::wake_settings(self);
            }
            BootAction::WakeMobileTabOwners => {
                let _ = dormant::wake_owners(self, |c| {
                    c.panels.iter().any(|p| {
                        p.spec
                            .mobile
                            .as_ref()
                            .is_some_and(|m| m.kind == PanelMobileKind::Tab)
                    })
                });
            }
            BootAction::WakeWindow => {
                if let Some(wake) = &*self.waker {
                    wake();
                }
            }
            BootAction::MarkEngineExplicit => engine::mark_explicit(self),
            BootAction::MarkPollDirty => poll_state::mark_dirty(self),
            #[cfg(not(target_arch = "wasm32"))]
            BootAction::OnBrowserPluginChanged => {
                crate::surfaces::browser::rpc::on_browser_plugin_changed(self);
            }
            #[cfg(not(target_arch = "wasm32"))]
            BootAction::OnLaterDrained => {
                poll_state::mark_dirty(self);
                crate::purge_free_pages_soft();
            }
            #[cfg(not(target_arch = "wasm32"))]
            BootAction::QueueLaterSlice => {
                self.later(Box::new(|app, tx| deferred::start_one_later(app, tx)));
            }
            #[cfg(not(target_arch = "wasm32"))]
            BootAction::RemovePlugin(index) => {
                self.plugins.list.remove(index);
            }
            #[cfg(target_arch = "wasm32")]
            BootAction::ClearSleepAfterRecord(id) => {
                self.plugins.sleep_after_record.remove(id);
            }
            #[cfg(target_arch = "wasm32")]
            BootAction::InsertSleepAfterRecord(id) => {
                self.plugins.sleep_after_record.insert(id.to_owned());
            }
            #[cfg(target_arch = "wasm32")]
            BootAction::SaveDormant => dormant::save(self),
            #[cfg(target_arch = "wasm32")]
            BootAction::MergeDormantRecords(parsed) => {
                self.plugins
                    .dormant
                    .records
                    .step(RecordsEvent::MergeMissing(parsed));
            }
            BootAction::PrintContribIndex => contrib::print_index(self),
            BootAction::MigratePairingKeepScreenActive(id) => {
                first_screen::migrate_pairing_keep_screen_active(self, id);
            }
            BootAction::BumpAsleepWait { id, wait } => {
                let should_bump = Tracked::untracked(&self.plugins)
                    .dormant
                    .asleep
                    .get(id)
                    .is_some_and(|a| a.wait < wait);
                if should_bump && let Some(a) = self.plugins.dormant.asleep.get_mut(id) {
                    a.wait = wait;
                }
            }
            BootAction::DriveLoad(index) => drive(self, index, LifeEvent::Load),
            BootAction::SetFolderWatcher(dirs) => {
                self.plugins.watcher = dirs.and_then(|d| hot::spawn(d, self.plugins.waker.clone()));
            }
            BootAction::CommitAdopted(adopted) => commit_adopted(self, *adopted),
            BootAction::LoadStoresForLater(ids) => {
                let keys = ids.into_iter().map(|id| self.plugins.record_key(&id).into_owned()).collect();
                stores::load(self, keys, true, |app, tx| core::finish_start_later(app, tx));
            }
            BootAction::EnsureEngineReady(tx) => {
                let _ = engine::ensure_ready(self, Some(tx));
            }
            BootAction::NotifyOpenPicker(tx) => {
                if let Some(kind) = self.composer_ext.pickers.open() {
                    crate::plugin_host::notify_picker_after_boot(self, kind, tx);
                }
            }
        }
    }

    fn run_bool(&mut self, action: BoolAction<'_>) -> bool {
        match action {
            BoolAction::RefreshRecords => {
                let Some((overrides, trusted)) = crate::storage::plugin_records() else {
                    return false;
                };
                self.plugins.disabled = overrides
                    .into_iter()
                    .filter(|(_, on)| !on)
                    .map(|(id, _)| id)
                    .collect();
                self.plugins.trusted = trusted;
                self.plugins.records_known = true;
                true
            }
            BoolAction::NeedStorage => crate::storage::need(),
            BoolAction::WakeUse(id) => dormant::wake(self, id, Why::Use),
            BoolAction::SleepRecorded(id) => dormant_sweep::sleep_recorded(self, id),
            #[cfg(not(target_arch = "wasm32"))] BoolAction::StartDormantAppHalf(id) => first_screen::start_dormant_app_half(self, id),
        }
    }

    fn spawn_folder_scan(&self, scan: FolderScan) {
        let deliver = self.deliverer();
        match scan {
            #[cfg(not(target_arch = "wasm32"))]
            FolderScan::Initial => {
                let p = plugins(self, ReadMode::Untracked);
                let (hooks, filter) = (self.compile_hooks(), (!crate::headless() && p.records_known).then(|| FolderScanFilter {
                    channel: services::app::channel(), disabled: p.disabled.clone(), trusted: p.trusted.clone(),
                    existing: p.list.iter().map(|e| (e.manifest.id.clone(), e.tier)).collect(),
                }));
                tasks::run(move || {
                    let entries = deferred::precompile_scanned_folders(sources::folders(), filter.as_ref(), |id| sources::builtin_ids().any(|b| b == id), hooks);
                    deliver(Box::new(move |app: &mut App, tx: &mut Tx| deferred::finish_read_folders_precompiled(app, entries, tx)));
                });
            }
            #[cfg(target_arch = "wasm32")]
            FolderScan::Initial => tasks::run(move || {
                let found = sources::folders();
                deliver(Box::new(move |app: &mut App, tx: &mut Tx| deferred::finish_read_folders(app, found, tx)));
            }),
            #[cfg(not(target_arch = "wasm32"))]
            FolderScan::RootWatcher => {
                services::app_meta::invalidate_local_options();
                tasks::run(move || {
                    let found = sources::folders();
                    deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                        watch_core::finish_root_scan(app, found, tx);
                    }));
                });
            }
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn root_watcher_untracked(&self) -> Option<&PluginRootWatcher> {
        self.kernel.slots.try_untracked(&PLUGIN_ROOT_WATCHER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn root_watcher_mut(&mut self) -> Option<&mut PluginRootWatcher> {
        self.kernel.slots.try_get_mut(&PLUGIN_ROOT_WATCHER)
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn root_watch_config(&self) -> (Vec<(Tier, PathBuf)>, Option<Waker>) {
        (sources::scan_roots(), self.plugins.waker.clone())
    }

    #[cfg(not(target_arch = "wasm32"))]
    fn compile_hooks(&self) -> CompileHooks {
        CompileHooks {
            prepare: prepare_compile_job,
            compile: lifecycle::compile_sources,
            box_compiled: engine::box_compiled,
            tag_thread: tag_compile_thread,
        }
    }
    #[cfg(not(target_arch = "wasm32"))] fn boot_slice_untracked(&self) -> Option<&BootSliceQueue> { self.kernel.slots.try_untracked(&BOOT_SLICE) }
    #[cfg(not(target_arch = "wasm32"))] fn boot_slice_mut(&mut self) -> &mut BootSliceQueue { self.kernel.slots.get_or_default_mut_untracked(&BOOT_SLICE) }

    #[cfg(target_arch = "wasm32")]
    fn step_page_later(&self, event: PageLaterEvent) -> PageLaterEffect {
        Tracked::untracked(&self.plugins).page_later.step(event)
    }

    #[cfg(target_arch = "wasm32")]
    fn spawn_page_later(&self, token: u64, after: Duration) {
        let deliver = self.deliverer();
        let _ = rune::task::spawn_after("plugin-later", after, move || {
            deliver(Box::new(move |app: &mut App, tx: &mut Tx| {
                deferred::start_one_later(app, tx, token);
            }));
        });
    }

    #[cfg(target_arch = "wasm32")]
    fn read_fresh_dormant_records(&self) -> Option<Arc<str>> {
        crate::storage::text_fresh(dormant::RECORDS.0, dormant::RECORDS.1)
    }
}

/// Both first-frame boot and the last macOS window can start a plugin before its window half.
pub(in crate::plugin_host::runtime) fn start_deferred_app_half(
    app: &App,
    found: &Found,
    entry: &str,
) {
    if let Some(eng) = engine::ready(app) {
        (eng.start_deferred_app_half)(app, found, entry);
    }
}
