//! Desktop-only host adapter implementing [`PluginDormancyHost`] for [`App`] and the three `App`
//! quiescent-certificate helpers used by `tick_cadence`.

#![forbid(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, VecDeque};
use std::rc::Rc;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::time::Duration;

use opencode_feature_plugin_dormancy::dormant::core;
use opencode_feature_plugin_dormancy::dormant::host::{
    ActiveRoute, AppHalfFlags, BoolAction, ContribsTarget, DeferredPlugin, DormancyAction as A,
    HostClock, HostQuery as Q, HostText, HostU64, NextDefer, PairQuery, PluginDormancyHost, PluginLife,
    PluginSlot, QuiescentCleanKey, ReadMode, ReadSideEffect, ServerEvent, ServerSourceEntry,
    SettingsPage, TimerQuery, TimingQuery, TranscriptProbe, VmScan, WarmthRefs, ZeroVmStamp,
};
use opencode_plugin_runtime::contribs::Contribs;
use opencode_plugin_runtime::dormant::{Asleep, Record, Records, Wait, record_kinds};
use opencode_plugin_runtime::machines::{Life, LiveVm};
use opencode_plugin_runtime::sources::Tier;
use rune::{Tracked, Tx};

use super::super::poll_state::{DormantWake, PluginPollSlot, plugin_quiescent_clean_due};
use super::super::{
    app_half, boot, engine, event_wakes, first_screen, hot, lifecycle, plugin, precompile, sidecar,
    sources,
};
use crate::App;
use crate::plugin_host::aux_windows::{AUX_MANAGER, has_open as aux_has_open};
use crate::plugin_host::bridge::command_flags;
use crate::plugin_host::cx::Dep;
use crate::plugin_host::native::embeds;
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::native::embeds::machine::EMBEDS;
use crate::plugin_host::ui::inspector::{InspectorState, PLUGIN_INSPECTOR};
use crate::plugin_host::ui::{prompt_dialog, tooltip};
use crate::plugin_host::{
    Overlay, PluginHost, bump, contrib, drive, drop_arc_value_off_ui, epoch, project_request,
    server_sources, servers, services, signal_epoch,
};
use crate::settings::pages::Page;

#[derive(Default)]
struct NextDeferSlot(Cell<NextDefer>);

static NEXT_DEFER: opencode_kernel::Slot<NextDeferSlot> = opencode_kernel::Slot::new();

/// The window is closing: its dormant plugins' app halves are no longer listed for it.
pub(super) fn close(host: &PluginHost) {
    host.dormant.precompile.clear_all();
    for id in host.dormant.asleep.keys() { core::release_app_half(id); }
}

/// Runs `f` on each dormant app half's recorded contributions, skipping currently running ones.
pub(super) fn each_app_half<R>(f: impl FnMut(&str, &Contribs) -> Option<R>) -> Vec<R> {
    let running: Vec<String> = app_half::each(|a| Some(a.half.id.to_string()));
    core::each_app_half(&running, f)
}

/// Whether session `session`'s side region is open on New tab (empty side strip, or adding a tab).
pub(super) fn shows_launchers(app: &App, session: &str) -> bool {
    let side_state = app.kernel.slots.get(&crate::panels::SIDE);
    let session = App::panel_root(app, session);
    let st = side_state.sessions.get(session);
    let side_open = if app.settings.shared_side_panel {
        side_state.shared_open.unwrap_or(false)
    } else {
        st.is_some_and(|st| st.visibility.open())
    };
    if !side_open { return false; }
    let has_side_tab = st.is_some_and(|st| {
        st.tab_state.tabs.all.iter().any(|k| {
            st.tab_state.tabs.panes.get(k).copied().unwrap_or(crate::panels::SessionPane::Side)
                != crate::panels::SessionPane::Bottom
        })
    });
    !has_side_tab || side_state.adding.iter().any(|n| n.session_id == session)
}

impl App {
    /// Earliest clock deadline (`f64`, or `f64::INFINITY` if none) for this window's quiescent plugin certificate.
    #[inline]
    pub(crate) fn plugin_quiescent_clean_due(&self) -> Option<f64> {
        let due = plugin_quiescent_clean_due(self)?;
        Some(sidecar::next_retry_due_clock(self).map_or(due, |retry| due.min(retry)))
    }

    #[inline]
    pub(crate) fn plugin_has_running_app_half(&self) -> bool { app_half::has_running() }

    #[inline]
    pub(crate) fn plugin_cert_queues_clean(&self, focused_pill: Option<&str>) -> bool {
        let p = plugins_untracked(self);
        !p.asked.get()
            && p.titlebar_focus.as_deref() == focused_pill
            && p.dormant.asked.borrow().is_empty()
            && p.events.borrow().is_empty()
            && p.pending_requests.borrow().is_empty()
            && p.watcher.as_ref().is_none_or(|w| !w.has_ready())
            && !engine::needs_poll(self)
            && !sidecar::has_pending_work(self)
    }
}

#[inline]
fn plugins_untracked(app: &App) -> &PluginHost { &**Tracked::untracked(&app.plugins) }

#[inline]
fn plugins_ref(app: &App, mode: ReadMode) -> &PluginHost {
    match mode {
        ReadMode::Tracked => &app.plugins,
        ReadMode::Untracked => &**Tracked::untracked(&app.plugins),
    }
}

#[inline]
fn plugin_life(life: &Life) -> PluginLife {
    match life {
        Life::Dormant => PluginLife::Dormant,
        Life::Loading => PluginLife::Loading,
        Life::Running(_) => PluginLife::Running,
        Life::Reloading(_) => PluginLife::Reloading,
        Life::Errored { error, .. } if error.contains("watchdog") => PluginLife::ErroredWatchdog,
        _ => PluginLife::Other,
    }
}

#[inline]
fn cell_tv<T>(t: &Tracked<T>) -> (u64, u64) { (Tracked::id(t), Tracked::version(t)) }

#[inline]
fn slot_tv<T: 'static>(app: &App, slot: &'static opencode_kernel::Slot<T>) -> (u64, u64) {
    app.kernel.slots.try_tracked(slot).map_or((0, 0), cell_tv)
}

#[cfg(feature = "alloc-sites")]
#[inline]
fn allow_quiesce() -> bool { false }

#[cfg(not(feature = "alloc-sites"))]
#[inline]
fn allow_quiesce() -> bool { !crate::headless() || crate::realtime() }

#[inline]
fn mix(acc: u64, v: u64) -> u64 { acc.rotate_left(13) ^ v.wrapping_mul(0x9e37_79b9_7f4a_7c15) }

#[inline]
fn merge_deadline(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    a.into_iter().chain(b).reduce(f64::min)
}

fn half_io_busy(half: &plugin::Half) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    let native_busy = half.procs.is_busy() || !half.held.borrow().is_empty();
    #[cfg(target_arch = "wasm32")]
    let native_busy = false;
    native_busy || half.sockets.is_busy() || half.watchers.is_busy() || half.has_in_flight_async()
}

fn mcp_tools_busy(plugins: &PluginHost, half: &plugin::Half) -> bool {
    let calls = plugins.mcp_calls.borrow();
    if calls.is_empty() { return false; }
    let c = half.contribs.borrow();
    calls.values().any(|(call, _)| c.mcp_tools.iter().any(|t| t.spec.name == call.name))
}

pub(in crate::plugin_host::runtime) fn mcp_tools_busy_at(app: &App, i: usize) -> bool {
    let p = plugins_untracked(app);
    mcp_tools_busy(p, &p.list[i].half)
}

fn has_native_browser_tabs(app: &App, id: &str) -> bool {
    #[cfg(not(target_arch = "wasm32"))]
    { id == crate::surfaces::browser::PLUGIN && !Tracked::untracked(&app.workspace_panes.browser).host.tabs().is_empty() }
    #[cfg(target_arch = "wasm32")]
    { let _ = (app, id); false }
}

pub(in crate::plugin_host::runtime) fn window_contract_busy(app: &App, i: usize, id: &str) -> bool {
    let plugins = plugins_untracked(app);
    plugins.list[i].half.adopted_vm.get().is_some_and(|vm| {
        let scope = services::store::window_scope(app);
        services::store::any_contract_owned_in_scope(id, plugin::Kind::Window, scope, vm, |is_reg, cid| {
            plugins.list.iter().enumerate().any(|(j, other)| {
                if j == i || !other.running() { return false; }
                let read_hit = other.half.reads.try_borrow().is_ok_and(|reads| {
                    reads.values().flatten().any(|dep| match dep {
                        Dep::Contract(c) => !is_reg && c == cid,
                        Dep::Registry(r) => is_reg && r == cid,
                        _ => false,
                    })
                });
                read_hit || other.half.adopted_vm.get().is_some_and(|ovm| other.half.has_contract_signal_listener(ovm, is_reg, cid))
            })
        })
    })
}

pub(in crate::plugin_host::runtime) fn has_visible_titlebar_item(app: &App, i: usize, id: &str) -> bool {
    let plugins = plugins_untracked(app);
    let p = &plugins.list[i];
    let c = p.half.contribs.borrow();
    if c.titlebar_items.is_empty() { return false; }
    if id != "updater" || crate::updater::pending_version_untracked(app).is_some() { return true; }
    let vm = p.half.adopted_vm.get();
    let answers = plugins.titlebar_answers.borrow();
    c.titlebar_items.iter().any(|item| answers.iter().find(|(k, e)| *k == item.key && e.vm == vm).is_some_and(|(_, e)| e.value.is_some()))
}

pub(in crate::plugin_host::runtime) fn app_half_entries(app: &App, id: &str) -> Vec<AppHalfFlags> {
    let plugins = plugins_untracked(app);
    app_half::each(|a| {
        (&*a.half.id == id).then(|| {
            let c = a.half.contribs.borrow();
            let has_source = !c.server_sources.is_empty();
            #[cfg(target_os = "macos")]
            let has_menubar = !c.menubar_items.is_empty();
            #[cfg(not(target_os = "macos"))]
            let has_menubar = false;
            drop(c);
            AppHalfFlags { mcp_busy: mcp_tools_busy(plugins, &a.half), has_menubar, has_source }
        })
    })
}

pub(in crate::plugin_host::runtime) fn evict_app_half_compiled(keep: &dyn Fn(&str) -> bool) -> usize {
    app_half::evict_compiled(keep)
}

pub(in crate::plugin_host::runtime) fn build_started_record(app: &App, index: usize) -> Option<(String, Record)> {
    let p = &app.plugins.list[index];
    let hash = sources::files_hash(&p.manifest.id, &p.origin, p.tier)?;
    let id = p.manifest.id.clone();
    let app_half = app_half::each(|a| (*a.half.id == *id).then(|| record_kinds(&a.half.contribs.borrow(), &["menubar_items", "mcp_tools"]))).into_iter().next().unwrap_or_default();
    let mut signals: Vec<String> = p.script().and_then(LiveVm::vm_id).and_then(|v| {
        p.half.signals.borrow().get(&v).map(|m| m.keys().filter(|n| !n.starts_with("ctx.") && !n.starts_with("editor.")).cloned().collect())
    }).unwrap_or_default();
    signals.sort();
    signals.dedup();
    Some((id, Record {
        hash, locale: opencode_i18n::locale().id().to_owned(),
        window: record_kinds(&p.half.contribs.borrow(), &[]), app: app_half,
        events: p.half.events.borrow().iter().map(|(_, prefix, _, _)| prefix.clone()).collect(), signals,
    }))
}

pub(in crate::plugin_host::runtime) fn write_records(json: String, forget_old_file: bool) {
    crate::storage::set(super::RECORDS.0, super::RECORDS.1, json);
    if forget_old_file { super::forget_old_file(); }
}

fn embeds_tv(app: &App) -> (u64, u64) {
    #[cfg(not(target_arch = "wasm32"))]
    { slot_tv(app, &EMBEDS) }
    #[cfg(target_arch = "wasm32")]
    { let _ = app; (0, 0) }
}

fn capture_zero_vm_stamp(app: &App, tx: &Tx, has_dormant_due: bool) -> ZeroVmStamp {
    let plugins = plugins_untracked(app);
    let flags = u8::from(App::settings_open(app))
        | (u8::from(App::narrow(app)) << 1)
        | (u8::from(crate::storage::is_ready()) << 2)
        | (u8::from(crate::menubar::is_active()) << 3)
        | (u8::from(crate::updater::shared_enabled()) << 4)
        | (u8::from(crate::launch::trace::held().is_some()) << 5)
        | (u8::from(has_dormant_due && tx.input_waiting()) << 6);
    ZeroVmStamp {
        plugins: cell_tv(&app.plugins), route: cell_tv(&app.route), tabs: cell_tv(&app.tabs),
        settings: cell_tv(&app.settings), sessions: cell_tv(&app.sessions),
        default_dir: cell_tv(&app.default_dir), source: cell_tv(&app.source),
        checkout: (Tracked::id(app.checkout.tracked()), app.checkout.version()),
        side: crate::panels::structural_version(app),
        settings_screen: slot_tv(app, &crate::settings::SETTINGS_SCREEN),
        settings_pages: slot_tv(app, &crate::settings::SETTINGS_PAGES),
        tooltip: slot_tv(app, &tooltip::TOOLTIP),
        composer_ghost: slot_tv(app, &services::composer_state::COMPOSER_GHOST),
        embeds: embeds_tv(app), timeline_nav: slot_tv(app, &services::timeline::TIMELINE_NAV),
        epoch: epoch(), contrib_epoch: contrib::epoch(), store_gen: services::store::generation(),
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        goal_epoch: event_wakes::goal_epoch(app),
        server_sources_ver: server_sources::version(),
        servers_ver: crate::servers::version(),
        servers_health_ver: crate::servers::health::version(),
        flags,
    }
}

fn capture_quiescent_clean_key(app: &App, tx: &Tx, has_dormant_due: bool) -> QuiescentCleanKey {
    let plugins = plugins_untracked(app);
    let flags = u16::from(plugins.dark.get())
        | (u16::from(plugins.window_blurred.get()) << 1)
        | (u16::from(crate::storage::is_ready()) << 2)
        | (u16::from(crate::menubar::is_active()) << 3)
        | (u16::from(crate::updater::shared_enabled()) << 4)
        | (u16::from(crate::launch::trace::held().is_some()) << 5)
        | (u16::from(has_dormant_due && tx.input_waiting()) << 6)
        | (u16::from(App::settings_open(app)) << 7)
        | (u16::from(App::narrow(app)) << 8);
    QuiescentCleanKey {
        wake_seq: plugins.wake_seq.load(Ordering::Acquire),
        media_wake_seq: plugins.media_wake_seq.load(Ordering::Acquire),
        servers: services::servers_version_parts(app),
        epochs: [
            epoch(), contrib::epoch(), signal_epoch(), services::store::generation(),
            event_wakes::goal_epoch(app), crate::updater::revision_untracked(app),
            opencode_kit::model::project_sandboxes_version(), crate::themes::generation(),
            services::app_meta::host_window_closed_seq(), services::app_meta::workspace_removed_seq(),
        ],
        theme_active: crate::themes::active(),
        locale: opencode_i18n::I18N.locale_untracked(),
        flags,
    }
}

fn scan_running_vms(app: &App) -> VmScan {
    if lifecycle::running_vm_count(app) == 0 {
        return VmScan {
            has_running_vm: false, any_watches_raw_transcript: false,
            any_watches_session_transcript: false, queues_clean: true,
            earliest_deadline: None, fingerprint: 0,
        };
    }
    let plugins = plugins_untracked(app);
    let cur_closed = services::app_meta::host_window_closed_seq();
    let cur_removed = services::app_meta::workspace_removed_seq();
    let (mut has_running_vm, mut raw, mut sess, mut queues_clean) = (false, false, false, true);
    let mut earliest_deadline = None;
    let mut fp = plugins.list.len() as u64;
    for p in &plugins.list {
        let half = &p.half;
        if let Some(script) = p.script() && (half.adopted_vm.get().is_some() || script.vm_id().is_some()) {
            has_running_vm = true;
            raw |= half.watches_raw_transcript();
            sess |= half.watches_session_transcript();
            #[cfg(not(target_arch = "wasm32"))]
            let procs_clean = !half.procs.has_pending();
            #[cfg(target_arch = "wasm32")]
            let procs_clean = true;
            queues_clean &= procs_clean && !half.watchers.has_pending() && !half.sockets.has_pending()
                && half.host_window_closed_seq.get() == cur_closed
                && half.workspace_removed_seq.get() == cur_removed;
            earliest_deadline = merge_deadline(earliest_deadline, script.next_deadline());
            fp = mix(fp, half.adopted_vm.get().unwrap_or(0));
            fp = mix(fp, script.version());
            fp = mix(fp, half.epoch.get());
            fp = mix(fp, u64::from(half.signal_mask.get()));
        } else {
            fp = mix(fp, u64::from(p.life.listed()));
        }
    }
    VmScan { has_running_vm, any_watches_raw_transcript: raw, any_watches_session_transcript: sess, queues_clean, earliest_deadline, fingerprint: fp }
}

fn host_queues_clean(app: &App, entry_epoch: u64, entry_store_gen: u64, dormant_ready: bool, timeline_anchor_synced: bool) -> bool {
    let plugins = plugins_untracked(app);
    if entry_epoch != epoch()
        || plugins.last_store_gen.get() != entry_store_gen
        || dormant_ready || !timeline_anchor_synced
        || !plugins.restarts.due.is_empty()
        || plugins.dormant.records.is_dirty()
        || !plugins.dormant.catch_up.is_empty()
        || matches!(plugins.project, project_request::State::Waiting { .. })
        || matches!(&plugins.overlay, Overlay::Popover { flyout, .. } if flyout.due().is_some())
        || plugins.watcher.as_ref().is_some_and(hot::Watcher::has_ready)
        || sidecar::has_pending_work(app)
        || !plugins.events.borrow().is_empty()
        || !plugins.pending_requests.borrow().is_empty()
        || plugins.shared.images.borrow().has_pending()
        || plugins.shared.videos.borrow().has_pending()
        || plugins.shared.audio.borrow().has_pending()
        || aux_has_open(app)
        || (plugins.boot.is_started() && plugins.synced.get() != contrib::epoch())
    {
        return false;
    }
    let slots = &app.kernel.slots;
    #[cfg(not(target_arch = "wasm32"))]
    let embeds_clean = slots.try_untracked(&EMBEDS).is_none_or(|e| e.entries.is_empty() && e.pending_cdp.is_empty() && e.inbound_messages.is_empty());
    #[cfg(target_arch = "wasm32")]
    let embeds_clean = true;
    embeds_clean && slots.try_untracked(&services::timeline::TIMELINE_NAV).is_none_or(|t| matches!(t.state, services::timeline::TimelineNavState::Idle))
}

fn earliest_window_timer_at(plugins: &PluginHost) -> Option<f64> {
    let mut earliest = None;
    for p in &plugins.list {
        if let Some(script) = p.script() && (p.half.adopted_vm.get().is_some() || script.vm_id().is_some()) {
            earliest = merge_deadline(earliest, script.next_deadline());
        }
    }
    earliest
}

fn eval_query(app: &App, query: Q<'_>) -> bool {
    match query {
        Q::EngineFailed => engine::is_failed(app),
        Q::DebugBarShown => first_screen::debug_bar_shown(),
        Q::MemoryLogActive => services::diag::memory_log_active(),
        Q::Headless => crate::headless(),
        Q::CanThrottle => crate::tick::can_throttle(app),
        Q::FrameBusy => crate::tick::can_throttle(app)
            && (crate::tick::is_persist_frame_busy()
                || crate::tick::is_resize_dragging(app)
                || crate::tick::is_scroll_or_drag_active()),
        Q::FlagPluginsEager => crate::flag("--plugins-eager"),
        Q::StorageReady => crate::storage::is_ready(),
        Q::SettingsOpen => App::settings_open(app),
        Q::Narrow => App::narrow(app),
        Q::MoreDrawerOpen => app.layout.narrow.more.is_open(),
        Q::AnyOtherLiveWindow => App::any_other_live_window(app),
        Q::HasReadyAsked => boot::has_ready_asked(app),
        Q::HasShownDormantPane => event_wakes::has_shown_dormant_pane(app),
        Q::GoalNeedsWake(s) => event_wakes::goal_needs_wake(app, s),
        Q::ComposerPillNeedsWake { id, session, include_goal } => event_wakes::composer_pill_needs_wake(app, id, session, include_goal),
        Q::HasVisibleComposerPill { index, id, session, record } => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { engine::ready(app).is_some_and(|eng| (eng.dormant_has_visible_composer_pill)(app, index, id, session, record)) }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { event_wakes::has_visible_composer_pill(app, index, id, session, record) }
        }
        Q::IsDeferred(id) => plugins_untracked(app).is_deferred(id),
        Q::IsDisabled(id) => plugins_untracked(app).is_disabled(id),
        Q::IsBackground(id) => !plugins_untracked(app).is_disabled(id) && boot::background(id),
        Q::EventsPendingUntracked => !plugins_untracked(app).events.borrow().is_empty(),
        Q::SwitcherOpen => app.kernel.slots.try_untracked(&crate::switcher::SWITCHER).is_some_and(|s| s.is_open()),
        Q::SuggestOpen => app.kernel.slots.try_untracked(&crate::suggestions::SUGGEST).is_some_and(|s| s.state.is_open()),
        Q::AnyPickerOpen => app.composer_ext.pickers.open().is_some(),
        Q::ModelPickerOpen => app.composer_ext.pickers.open() == Some(crate::pickers::Kind::Model),
        Q::ShowsLaunchers(s) => shows_launchers(app, s),
        Q::LauncherNeeds { id, bundled, record } => command_flags::launcher_needs_wake(id, bundled, record),
        Q::RecordNeedsWake { id, bundled, kind, record, fns } => command_flags::record_needs_wake(id, bundled, kind, record, fns),
        Q::RecordSlotShown { id, record } => first_screen::record_slot_shown(app, id, record),
        Q::RecordSlotShownForSession { id, session, record } => first_screen::record_slot_shown_for_session(app, id, session, record),
        Q::NeedsFileViewer { record, file_instances } => first_screen::needs_file_viewer(record, file_instances),
        Q::PrecompileNeeds(id) => precompile::needs(app, id),
        Q::PrecompileInFlight(id) => precompile::is_in_flight(app, id),
        Q::HasVisibleTitlebarItem { index, id } => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { engine::ready(app).is_some_and(|eng| (eng.dormant_has_visible_titlebar_item)(app, index, id)) }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { has_visible_titlebar_item(app, index, id) }
        }
        Q::TranscriptHasCodeBlock { session, langs } => Tracked::untracked(&app.transcripts).get(session).is_some_and(|t| {
            first_screen::messages_have_code_block(&t.messages, langs, first_screen::CODE_BLOCK_SCAN_BUDGET_BYTES)
        }),
        Q::SourceRemembers(id) => server_sources::remembers(id),
        Q::SourceHasPending(id) => server_sources::pending_sources().iter().any(|(p, _)| p == id),
        Q::SourceAuthenticating(id) => servers::authenticating_plugin(id),
        Q::SourceHasLiveCover { id, source } => {
            let p = plugins_untracked(app);
            p.find(id).is_some_and(|i| p.list[i].half.contribs.borrow().server_sources.iter().any(|c| c.spec.id == source && c.f("cover").is_some()))
        }
        Q::WindowHalfIoBusy(i) => half_io_busy(&plugins_untracked(app).list[i].half),
        Q::AudioBusy(id) => plugins_untracked(app).shared.audio.borrow().is_busy_for(id),
        Q::HasNativeBrowserTabs(id) => has_native_browser_tabs(app, id),
        Q::DialogOwnedBy(id) => plugins_untracked(app).dialog.as_ref().is_some_and(|d| &*d.plugin == id),
        Q::OverlayOwnedBy(id) => matches!(&plugins_untracked(app).overlay, Overlay::Popover { plugin, .. } | Overlay::PillMenu { plugin, .. } if &**plugin == id),
        Q::AuxWindowOpenFor(id) => app.kernel.slots.try_untracked(&AUX_MANAGER).is_some_and(|m| m.entries.iter().any(|((p, _), e)| &**p == id && e.phase.is_open())),
        Q::InspectorOpenFor(id) => app.kernel.slots.try_untracked(&PLUGIN_INSPECTOR).is_some_and(|s| matches!(&s.state, InspectorState::Open(sess) if sess.plugin_id == id)),
        Q::McpToolsBusy(i) => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { engine::ready(app).is_some_and(|eng| (eng.dormant_mcp_tools_busy)(app, i)) }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { mcp_tools_busy_at(app, i) }
        }
        Q::WindowContractBusy { index, id } => {
            #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
            { engine::ready(app).is_some_and(|eng| (eng.dormant_window_contract_busy)(app, index, id)) }
            #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
            { window_contract_busy(app, index, id) }
        }
        Q::HasEmbeds(id) => embeds::has_any(app, id),
        Q::PromptDialogOpen => prompt_dialog::is_open(app),
        Q::HasPendingRequest(id) => plugins_untracked(app).pending_requests.borrow().iter().any(|(p, _)| &**p == id),
        Q::HasUsageBadge(id) => {
            let p = plugins_untracked(app);
            p.model_badges.get(id).is_some_and(|(_, m)| !m.is_empty()) || p.go_usage.contains_key(id)
        }
        Q::ThemeOwnedBy(id) => app.settings.theme.strip_prefix(id).is_some_and(|r| r.starts_with(':')),
        Q::AppHalfHasRunning => app_half::has_running(),
        Q::AppHalfInFlightAsync(id) => app_half::each(|a| (&*a.half.id == id).then(|| a.half.has_in_flight_async())).into_iter().any(|b| b),
        Q::AppHalfIoBusy(id) => app_half::each(|a| (&*a.half.id == id).then(|| half_io_busy(&a.half))).into_iter().any(|b| b),
        Q::AllowQuiesce => allow_quiesce(),
        Q::MetricsFlagEnabled => lifecycle::metrics_flag_enabled(),
        Q::SidecarHasPendingWork => sidecar::has_pending_work(app),
        Q::CertQueuesClean { focused_pill } => App::plugin_cert_queues_clean(app, focused_pill),
        Q::WatchedStampMatches(stamp) => crate::panels::plugin_watched_stamp_matches(app, stamp),
        Q::TitlebarFocusMatches(pill) => plugins_untracked(app).titlebar_focus.as_deref() == pill,
        Q::HostAskedUntracked => plugins_untracked(app).asked.get(),
        Q::HostQueuesClean { entry_epoch, entry_store_gen, dormant_ready, timeline_anchor_synced } => {
            host_queues_clean(app, entry_epoch, entry_store_gen, dormant_ready, timeline_anchor_synced)
        }
    }
}

impl PluginDormancyHost for App {
    fn asleep(&self, mode: ReadMode) -> &BTreeMap<String, Asleep> { &plugins_ref(self, mode).dormant.asleep }
    fn asleep_mut(&mut self) -> &mut BTreeMap<String, Asleep> { &mut self.plugins.dormant.asleep }
    fn asked(&self, mode: ReadMode) -> &RefCell<Vec<(String, Wait)>> { &plugins_ref(self, mode).dormant.asked }
    fn records(&self, mode: ReadMode) -> &Records { &plugins_ref(self, mode).dormant.records }
    fn records_mut(&mut self) -> &mut Records { &mut self.plugins.dormant.records }

    fn ensure_records_mut(&mut self) -> &mut Records {
        let d = &mut self.plugins.dormant;
        d.ensure_read();
        &mut d.records
    }
    fn catch_up_mut(&mut self) -> &mut BTreeMap<String, Vec<ServerEvent>> { &mut self.plugins.dormant.catch_up }
    fn watchdog_retries_mut(&mut self) -> &mut BTreeMap<String, u8> { &mut self.plugins.dormant.watchdog_retries }
    fn idle_wake_untracked(&self) -> &DormantWake { &plugins_untracked(self).dormant.idle_wake }
    fn next_defer_cell(&self) -> Option<&Cell<NextDefer>> { self.kernel.slots.try_untracked(&NEXT_DEFER).map(|s| &s.0) }
    fn next_defer_cell_or_init(&mut self) -> &Cell<NextDefer> { &self.kernel.slots.get_or_default_untracked(&NEXT_DEFER).0 }
    fn poll_slot_untracked(&self) -> Option<&PluginPollSlot> { self.kernel.slots.try_untracked(&super::PLUGIN_POLL_STATE) }

    fn warmth_untracked(&self) -> WarmthRefs<'_> {
        let active = &plugins_untracked(self).dormant.active;
        WarmthRefs { sweep: &active.sweep, warmth: &active.warmth, code_block_cache: &active.code_block_cache }
    }

    fn query(&self, query: Q<'_>) -> bool { eval_query(self, query) }

    fn text(&self, query: HostText) -> Option<&str> {
        match query {
            HostText::ActiveSessionId => App::active_session_id(self),
            HostText::NarrowView => Some(App::narrow_view(self)),
            HostText::MoreDrawnView => self.layout.narrow.more.drawn_view(),
            HostText::ActiveRouteServerKey => match Tracked::untracked(&self.route) {
                crate::Route::Session { server, .. } => Some(server.as_str()),
                crate::Route::Draft(tab_id) => Tracked::untracked(&self.tabs).iter().find(|t| t.id == *tab_id).map(|t| t.server.as_str()),
                crate::Route::Home | crate::Route::Automations => None,
            },
        }
    }

    fn scalar(&self, query: HostU64<'_>) -> u64 {
        match query {
            HostU64::Epoch => epoch(),
            HostU64::StoreGen => services::store::generation(),
            HostU64::GoalEpoch => event_wakes::goal_epoch(self),
            HostU64::WakeSeq => plugins_untracked(self).wake_seq.load(Ordering::Acquire),
            HostU64::MediaWakeSeq => plugins_untracked(self).media_wake_seq.load(Ordering::Acquire),
            HostU64::RunningVmCount => u64::from(lifecycle::running_vm_count(self)),
            HostU64::PrecompileAvailableSlots => precompile::available_slots(self) as u64,
            HostU64::PluginCount(mode) => plugins_ref(self, mode).list.len() as u64,
            HostU64::DeferredLen(mode) => plugins_ref(self, mode).boot.later().len() as u64,
            HostU64::WatchdogRetries(id) => u64::from(plugins_untracked(self).dormant.watchdog_retries.get(id).copied().unwrap_or(0)),
        }
    }

    fn clock_secs(&self, query: HostClock) -> f64 {
        match query {
            HostClock::Window => *self.clock,
            HostClock::AppHalfNow(now) => app_half::clock_now(now),
        }
    }

    fn timing(&self, query: TimingQuery<'_>) -> Option<Duration> {
        match query {
            TimingQuery::LaunchTraceHeld => crate::launch::trace::held(),
            TimingQuery::IdleAfter => Some(crate::idle::AFTER),
            TimingQuery::IdleQuietFor => Some(crate::idle::quiet_for()),
            TimingQuery::PrecompilePoolWait(now) => precompile::pool_wait(self, now),
            TimingQuery::PrecompileRemainingWait(id, now) => precompile::remaining_wait(self, id, now),
        }
    }

    fn pair(&self, query: PairQuery) -> (u64, u64) {
        match query {
            PairQuery::TranscriptCellTv => cell_tv(&self.transcripts),
            PairQuery::SessionSignalVersion(id, ver) => self.transcript_edits.session_signal_version(id, ver),
        }
    }

    fn plugin_slot(&self, index: usize, mode: ReadMode) -> PluginSlot<'_> {
        let p = &plugins_ref(self, mode).list[index];
        PluginSlot {
            id: p.manifest.id.as_str(), tier: p.tier, life: plugin_life(&p.life),
            has_app_half_manifest: p.manifest.app.is_some(),
            supports_dormancy: sources::supports_dormancy(p.tier),
        }
    }

    fn find_plugin(&self, id: &str, mode: ReadMode) -> Option<usize> { plugins_ref(self, mode).find(id) }

    fn plugin_record_hash(&self, index: usize, mode: ReadMode) -> Option<String> {
        let p = &plugins_ref(self, mode).list[index];
        sources::files_hash(&p.manifest.id, &p.origin, p.tier)
    }

    fn any_deferred(&self, mode: ReadMode, pred: &mut dyn FnMut(DeferredPlugin<'_>) -> bool) -> bool {
        plugins_ref(self, mode).boot.later().iter().any(|f| pred(DeferredPlugin { id: f.manifest.id.as_str(), tier: f.tier }))
    }

    fn with_contribs(&self, target: ContribsTarget<'_>, mode: ReadMode, f: &mut dyn FnMut(&Contribs) -> bool) -> bool {
        let plugins = plugins_ref(self, mode);
        match target {
            ContribsTarget::ById(id) => plugins.half(id).is_some_and(|h| f(&h.contribs.borrow())),
            ContribsTarget::At(i) => f(&plugins.list[i].half.contribs.borrow()),
        }
    }

    fn source_contributions(&self, id: &str) -> &'static [&'static str] { sources::contributions(id) }

    fn server_sources_all(&self) -> Vec<ServerSourceEntry> {
        server_sources::all().into_iter().map(|(plugin, _, rec)| ServerSourceEntry { plugin, id: rec.id, source: rec.source, state: rec.state }).collect()
    }

    fn running_app_half_ids(&self) -> Vec<String> { app_half::each(|a| Some(a.half.id.to_string())) }
    fn bundled_app_half_ids(&self) -> Vec<Rc<str>> { app_half::each(|a| (a.half.tier == Tier::Bundled).then(|| a.half.id.clone())) }

    fn app_half_entries(&self, id: &str) -> Vec<AppHalfFlags> {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { engine::ready(self).map_or_else(Vec::new, |eng| (eng.dormant_app_half_entries)(self, id)) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { app_half_entries(self, id) }
    }

    fn evict_app_half_compiled(&self, keep: &dyn Fn(&str) -> bool) -> usize {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { engine::ready(self).map_or(0, |eng| (eng.dormant_evict_app_half_compiled)(keep)) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { evict_app_half_compiled(keep) }
    }

    fn active_settings_page(&self) -> Option<SettingsPage<'_>> {
        let page = &self.kernel.slots.try_untracked(&crate::settings::SETTINGS_PAGES)?.page;
        Some(match page {
            Page::General => SettingsPage::General,
            Page::Extensions => SettingsPage::Extensions,
            Page::Shortcuts => SettingsPage::Shortcuts,
            Page::Servers => SettingsPage::Servers,
            Page::Plugin(key) => SettingsPage::Plugin(key.as_str()),
            other => SettingsPage::Other(other.id()),
        })
    }

    fn active_route_untracked(&self) -> ActiveRoute<'_> {
        match Tracked::untracked(&self.route) {
            crate::Route::Home => ActiveRoute::Home,
            crate::Route::Automations => ActiveRoute::Automations,
            crate::Route::Draft(id) => ActiveRoute::Draft(id.as_str()),
            crate::Route::Session { id, .. } => ActiveRoute::Session(id.as_str()),
        }
    }

    fn shown_panel_tabs(&self, session: &str) -> Vec<(&str, &str)> { first_screen::shown_panel_tabs(self, session) }

    fn transcript_probe(&self, session: &str) -> TranscriptProbe {
        if Tracked::untracked(&self.transcripts).contains_key(session) {
            TranscriptProbe::Loaded { version: App::own_transcript_version(self, session) }
        } else if Tracked::untracked(&self.launch).cold_transcripts.contains_key(session) {
            TranscriptProbe::ColdPreview
        } else {
            TranscriptProbe::Missing
        }
    }

    fn capture_zero_vm_stamp(&self, tx: &Tx, has_dormant_due: bool) -> ZeroVmStamp { capture_zero_vm_stamp(self, tx, has_dormant_due) }
    fn capture_quiescent_clean_key(&self, tx: &Tx, has_dormant_due: bool) -> QuiescentCleanKey { capture_quiescent_clean_key(self, tx, has_dormant_due) }
    fn scan_running_vms(&self) -> VmScan { scan_running_vms(self) }
    fn render_anchor_state(&self) -> (u64, bool) { services::timeline::render_anchor_state(self) }

    fn capture_running_vm_cells(&self) -> [(u64, u64); 10] {
        [
            cell_tv(&self.plugins), cell_tv(&self.route), cell_tv(&self.tabs),
            crate::panels::structural_version(self), slot_tv(self, &crate::settings::SETTINGS_SCREEN),
            slot_tv(self, &crate::settings::SETTINGS_PAGES),
            (Tracked::id(self.checkout.tracked()), self.checkout.version()),
            slot_tv(self, &AUX_MANAGER), embeds_tv(self), slot_tv(self, &services::timeline::TIMELINE_NAV),
        ]
    }

    fn timer_deadline(&self, query: TimerQuery) -> Option<f64> {
        match query {
            TimerQuery::EarliestWindow => earliest_window_timer_at(plugins_untracked(self)),
            TimerQuery::AppHalfNext => app_half::next_timer_at(),
        }
    }

    fn app_half_probe_idle(&self, app_now: f64, entry_epoch: u64, entry_store_gen: u64) -> (bool, Option<f64>) {
        app_half::probe_idle(self, app_now, entry_epoch, entry_store_gen)
    }

    fn build_started_record(&self, index: usize) -> Option<(String, Record)> {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        { engine::ready(self).and_then(|eng| (eng.dormant_build_started_record)(self, index)) }
        #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
        { build_started_record(self, index) }
    }

    fn install_dormant_contribs(&self, index: usize, contribs: Contribs) -> String {
        let p = &self.plugins.list[index];
        let id = p.manifest.id.clone();
        sources::intern_origin_icons(&id, &p.origin);
        *p.half.contribs.borrow_mut() = contribs;
        p.half.epoch.set(p.half.epoch.get() + 1);
        contrib::bump();
        if matches!(p.life, Life::Discovered) {
            precompile::retain_origin(self, &id, &p.origin);
        } else {
            precompile::clear(self, &id);
        }
        id
    }

    fn filter_pending_events(&self, events: VecDeque<ServerEvent>) -> Vec<ServerEvent> {
        let pending = self.plugins.events.borrow();
        events.into_iter().filter(|e| !pending.iter().any(|p| p.0 == e.0 && p.1 == e.1 && (Arc::ptr_eq(&p.2, &e.2) || p.2 == e.2))).collect()
    }

    fn note_event(&self, event: ReadSideEffect) {
        match event {
            ReadSideEffect::DropEventValue(val) => drop_arc_value_off_ui(val),
            ReadSideEffect::WakeWindow => if let Some(wake) = &*self.waker { wake(); },
            ReadSideEffect::PrecompileStart { id, now } => precompile::start(self, &id, now),
        }
    }

    fn adopt_asked_later(&mut self, asked: Vec<(String, Wait)>, tx: &mut Tx) -> bool { boot::adopt_asked_later(self, asked, tx) }

    fn run(&mut self, action: A<'_>) {
        match action {
            A::WriteRecords { json, forget_old_file } => {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                if let Some(eng) = engine::ready(self) { (eng.dormant_write_records)(json, forget_old_file); }
                #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
                write_records(json, forget_old_file);
            }
            #[cfg(target_arch = "wasm32")]
            A::MergeFreshRecords => {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                if let Some(eng) = engine::ready(self) { (eng.dormant_merge_fresh_records)(self); }
                #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
                boot::merge_fresh_dormant_records(self);
            }
            A::Drive { index, event } => drive(self, index, event),
            A::MarkEngineExplicit => engine::mark_explicit(self),
            A::ClearPluginContribs(i) => *self.plugins.list[i].half.contribs.borrow_mut() = Contribs::default(),
            A::ClearPluginContribsById(id) => if let Some(half) = self.plugins.half(id) { *half.contribs.borrow_mut() = Contribs::default(); },
            A::BumpEpoch => bump(),
            A::BumpContribEpoch => contrib::bump(),
            A::ForgetDesktopState(id) => {
                precompile::clear(self, id);
                self.plugins.dormant.active.forget(id);
                self.plugins.clear_model_badges(id, None);
                services::shaders::reap_plugin(self, id, None);
                services::session::owners::reap_plugin(self, id, None);
                services::mentions::clear_plugin(self, id);
            }
            A::ForgetActiveOnly(id) => plugins_untracked(self).dormant.active.forget(id),
            A::DozeOwed => boot::doze_owed(self),
            A::AdoptLaterForSession(s) => boot::adopt_later_for_session(self, s),
            A::PruneMismatchedBadges => event_wakes::prune_mismatched_badges(self),
            A::NoteGoalSlept => event_wakes::note_goal_slept(self),
            A::PrecompileEvictLoaded => { let _ = precompile::evict_loaded(self); }
            A::StopAppHalf(id) => app_half::stop(id),
            #[cfg(not(target_arch = "wasm32"))]
            A::PurgeFreePagesSoft => crate::purge_free_pages_soft(),
        }
    }

    fn run_bool(&mut self, action: BoolAction<'_>) -> bool {
        match action {
            BoolAction::AdoptLaterKinds(kinds) => boot::adopt_later_kinds(self, kinds),
            BoolAction::WakeShownPanePlugins => event_wakes::wake_shown_pane_plugins(self),
            BoolAction::StartAppHalf(id) => lifecycle::start_app_half(self, id),
        }
    }
}
