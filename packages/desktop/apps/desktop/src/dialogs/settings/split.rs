//! Lazy WebAssembly code-splitting boundary (`#[rune::split("settings")]`) for Settings UI,
//! page machines, polls, overlays, and server jobs.
//!
//! Persistent state (`Settings`, `SettingsScreen`, `pages::State`), `stored::{load, save}`,
//! shared row builders (`rows::*`), `experimental::PREFERENCES`, and Command Palette search
//! (`search::{palette_settings, find_by_id}`) remain in `main.wasm`. On native desktop and
//! unsplit `-Dev` web builds, [`SplitSlot::load`] resolves synchronously in zero frames.

use std::collections::VecDeque;

use opencode_feature_settings::{
    ABOUT_NOTICES_OVERLAY_ID, AboutInfo, DEVICE_PAIR_OVERLAY_ID, GuiPluginRow, OVERLAY_ID, SettingsJob, apply_reply, back_to_app,
    close_settings, execute_request, open_settings_at, open_settings_on_server_tx, page, pages,
    search, settings_key, toggle_settings,
};
use opencode_i18n::t;
use opencode_kernel::{AppOverlays, Slot};
use opencode_kit::integration::McpServer;
use opencode_kit::servers::ServerKey;
use rune::lazy::{LazyError, LazyView};
use rune::split::{SplitError, SplitSlot, slot};
use rune::{Cx, El, Key, KeyEvent, Tx, Waker, col, el, row, text};
use rune_kit::ButtonVariant;
use session_view::palette::Pal;

use super::{
    SETTINGS_PAGES, SETTINGS_SCREEN, about_other_contributors, before_settings_open_app,
    on_toggle_settings_opened_app, restore_focus_after_settings_close_app, trace_about_wordmark,
    updater_fallback,
};
use crate::jobs::Apply;
use crate::palette::kit;
use crate::surfaces::split::reload_browser_page;
use crate::{App, widgets};

/// Per-window split slot and queued actions for the `settings` Wasm chunk (`0` new `App` fields).
pub(crate) static SETTINGS_SPLIT: Slot<SettingsSplit> = Slot::new_untracked_mut();

/// Overlays hosted inside the `settings` split chunk.
#[derive(Clone, Copy)]
pub(crate) enum SettingsOverlay {
    AboutNotices,
    DevicePair,
    WorktreeDelete,
    GoUsage,
    ThemePicker,
    FontPicker,
    ProviderRemoval,
}

/// Server/SSE invalidations forwarded to Settings pages once the chunk has loaded.
pub(crate) enum SettingsInvalidation<'a> {
    ServerReconnected(&'a ServerKey),
    GoUsage(&'a ServerKey),
    SkillUpdated(Option<&'a str>),
    ConfigUpdated(Option<&'a str>),
    PluginUpdated(Option<&'a str>),
    DevicesUpdated,
}

enum PendingSettingsAction {
    OpenAt(pages::Page),
    OpenPage(pages::Page),
    OpenOnServer { server: ServerKey, page: pages::Page },
    OpenFromToggle,
    EditProject(String),
    Reveal(Box<search::Entry>),
}

/// Explicit coordination phase for loading and initializing the `settings` chunk.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum LoadPhase {
    #[default]
    Idle,
    Requested,
    Initialized,
}

/// `Copy` vtable of plain function pointers returned across the `#[rune::split("settings")]` boundary.
#[derive(Clone, Copy)]
pub(crate) struct SettingsModule {
    pub(crate) render_page: fn(&App, &Pal, (f32, f32)) -> El,
    pub(crate) poll_search_and_models: fn(&mut App, &mut Tx) -> bool,
    pub(crate) poll_servers_unavailable: fn(&mut App, &mut Tx),
    pub(crate) poll_worktrees: fn(&mut App, &mut Tx) -> bool,
    pub(crate) poll_project: fn(&mut App, &mut Tx) -> bool,
    pub(crate) poll_about: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) poll_devices: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) poll_theme_picker: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) poll_projects: fn(&mut App) -> bool,
    pub(crate) settings_key: fn(&mut App, &KeyEvent, &mut Tx) -> bool,
    pub(crate) open_settings_at: fn(&mut App, pages::Page),
    pub(crate) open_settings_page: fn(&mut App, pages::Page, &mut Tx),
    pub(crate) open_settings_on_server_tx: fn(&mut App, ServerKey, pages::Page, &mut Tx),
    pub(crate) toggle_settings: fn(&mut App, &mut Tx),
    pub(crate) close_settings: fn(&mut App),
    pub(crate) back_to_app: fn(&mut App, &mut Tx),
    pub(crate) edit_project: fn(&mut App, &str, &mut Tx),
    pub(crate) reveal_entry: fn(&mut App, &search::Entry, &mut Tx),
    pub(crate) show_page: fn(&mut App, pages::Page),
    pub(crate) render_overlay: fn(&App, &Pal, &mut Cx<App>, SettingsOverlay) -> Vec<El>,
    pub(crate) dismiss_overlay: fn(&mut App, &mut Tx, SettingsOverlay),
    pub(crate) key_overlay: fn(&mut App, &KeyEvent, &mut Tx, SettingsOverlay) -> bool,
    pub(crate) on_invalidate: fn(&mut App, SettingsInvalidation<'_>),
    pub(crate) sync_appearance_fields: fn(&mut App),
    pub(crate) plugin_server_row: fn(&App, &Pal, &str) -> Option<El>,
    pub(crate) plugin_page_view: fn(&App, &Pal, &str) -> Option<(String, String, El, Option<El>)>,
    pub(crate) plugin_sections_for_page: fn(&App, &Pal, &str) -> Vec<El>,
    pub(crate) gui_plugin_rows: fn(&App, &Pal) -> Vec<GuiPluginRow>,
    pub(crate) plugin_extensions_section: fn(&App, &Pal) -> Option<El>,
    pub(crate) developer_section: fn(&App, &Pal) -> Option<El>,
    pub(crate) about_info: fn(&App) -> AboutInfo,
    pub(crate) on_wordmark_tick: fn(f64, &str),
    pub(crate) mcp_row_trailing: fn(&App, &Pal, &str, &McpServer) -> El,
    pub(crate) spawn_job: fn(&mut App, SettingsJob),
    pub(crate) reveal_of: fn(&App, &str) -> Option<bool>,
    pub(crate) reveal_stamp: fn(&App) -> Option<(&str, bool)>,
    pub(crate) revealed_target: fn(&App) -> Option<&str>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) finish_projects_install: fn(&mut App, &mut Tx) -> bool,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) on_settings_closed_agent_models: fn(),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) clear_role_edit_gens: fn(),
}

/// Per-window loader slot and pending-action queue stored in [`SETTINGS_SPLIT`].
pub(crate) struct SettingsSplit {
    pub(crate) slot: SplitSlot<SettingsModule>,
    pending: VecDeque<PendingSettingsAction>,
    phase: LoadPhase,
}

impl Default for SettingsSplit {
    fn default() -> Self {
        Self { slot: slot(load_settings_module), pending: VecDeque::new(), phase: LoadPhase::Idle }
    }
}

impl SettingsSplit {
    pub(crate) fn set_waker(&mut self, waker: Waker) { self.slot.set_waker(waker); }

    fn needs_poll(&self) -> bool {
        self.slot.is_loading() || !self.pending.is_empty() || self.phase == LoadPhase::Requested
    }
}

/// Installs all seven Settings page `split_bridge` core-ops and hook tables (idempotent).
///
/// Called only from [`load_settings_module`] on split `wasm32` builds so those page modules stay
/// inside the `settings` chunk, and once during setup on unsplit `wasm32` builds before Frame 0.
#[cfg(target_arch = "wasm32")]
#[inline(never)]
pub(super) fn install_page_bridges() {
    use pages::{about, extensions, models, project, providers, shortcuts, worktrees};
    if !about::split_bridge::has_core_ops() { about::split_bridge::install_core_ops(about::split_bridge::build_core_ops::<App>()); }
    about::split_bridge::install_for::<App>();
    if !extensions::split_bridge::has_core_ops() { extensions::split_bridge::install_core_ops(extensions::split_bridge::build_core_ops::<App>()); }
    extensions::split_bridge::install_for::<App>();
    if !models::split_bridge::has_core_ops() { models::split_bridge::install_core_ops(models::split_bridge::build_core_ops::<App>()); }
    models::split_bridge::install_for::<App>();
    if !project::split_bridge::has_core_ops() { project::split_bridge::install_core_ops(project::split_bridge::build_core_ops::<App>()); }
    project::split_bridge::install_for::<App>();
    if !providers::split_bridge::has_core_ops() { providers::split_bridge::install_core_ops(providers::split_bridge::build_core_for::<App>()); }
    providers::split_bridge::install_for::<App>();
    if !shortcuts::split_bridge::has_core_ops() { shortcuts::split_bridge::install_core_ops(shortcuts::split_bridge::build_core_ops::<App>()); }
    shortcuts::split_bridge::install_for::<App>();
    if !worktrees::split_bridge::has_core_ops() { worktrees::split_bridge::install_core_ops(worktrees::split_bridge::build_core_ops::<App>()); }
    worktrees::split_bridge::install_for::<App>();
}

#[rune::split("settings")]
pub(crate) async fn load_settings_module() -> SettingsModule {
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    install_page_bridges();
    SettingsModule {
        render_page: |s, p, sz| page(s, p, sz),
        poll_search_and_models: |s, tx| search::poll(s, tx) | pages::models::poll(s, tx),
        poll_servers_unavailable: |s, tx| pages::servers::unavailable::poll(s, tx),
        poll_worktrees: |s, tx| pages::worktrees::poll(s, tx),
        poll_project: |s, tx| pages::project::poll(s, tx),
        poll_about: |s, now, tx| pages::about::poll(s, now, tx),
        poll_devices: |s, now, tx| pages::devices::poll(s, now, tx),
        poll_theme_picker: |s, now, tx| pages::theme_picker::poll(s, now, tx),
        poll_projects: |s| pages::projects::poll(s),
        settings_key: |s, ev, tx| settings_key(s, ev, tx),
        open_settings_at: |s, pg| open_settings_at(s, pg),
        open_settings_page: |s, pg, tx| pages::open_page(s, pg, tx),
        open_settings_on_server_tx: |s, srv, pg, tx| open_settings_on_server_tx(s, srv, pg, tx),
        toggle_settings: |s, tx| toggle_settings(s, tx),
        close_settings: |s| close_settings(s),
        back_to_app: |s, tx| back_to_app(s, tx),
        edit_project: |s, dir, tx| pages::project::edit_project(s, dir, tx),
        reveal_entry: |s, entry, tx| search::reveal(s, entry, tx),
        show_page: |s, pg| pages::show_page(s, pg),
        render_overlay: render_overlay_impl,
        dismiss_overlay: dismiss_overlay_impl,
        key_overlay: key_overlay_impl,
        on_invalidate: on_invalidate_impl,
        sync_appearance_fields: sync_appearance_fields_impl,
        plugin_server_row: plugin_server_row_impl,
        plugin_page_view: plugin_page_view_impl,
        plugin_sections_for_page: plugin_sections_for_page_impl,
        gui_plugin_rows: |s, p| crate::plugin_host::gui_plugin_rows(s, p),
        plugin_extensions_section: |s, p| crate::plugin_host::settings_section(s, p),
        developer_section: |s, p| Some(crate::glitch::settings_section(s, p)),
        about_info: about_info_impl,
        on_wordmark_tick: trace_about_wordmark,
        mcp_row_trailing: |s, p, dir, srv| crate::mcp::view::trailing(s, p, dir, srv),
        spawn_job: spawn_job_impl,
        reveal_of: |s, target| search::reveal_of(s, target),
        reveal_stamp: |s| search::reveal_stamp(s),
        revealed_target: |s| search::revealed_target(s),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        finish_projects_install: |s, tx| pages::project::split_bridge::finish_install(s, tx, false),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        on_settings_closed_agent_models: pages::project::split_bridge::on_settings_closed_agent_models,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        clear_role_edit_gens: pages::project::split_bridge::clear_role_edit_gens,
    }
}

fn render_overlay_impl(s: &App, p: &Pal, cx: &mut Cx<App>, which: SettingsOverlay) -> Vec<El> {
    match which {
        SettingsOverlay::AboutNotices => pages::about::notices_dialog(s, p, cx),
        SettingsOverlay::DevicePair => pages::devices::dialog(s, p, cx),
        SettingsOverlay::WorktreeDelete => pages::worktrees::dialog(s, p, cx),
        SettingsOverlay::ProviderRemoval if s.settings_open() => pages::providers::confirmation(s, p, cx),
        SettingsOverlay::ProviderRemoval | SettingsOverlay::GoUsage | SettingsOverlay::ThemePicker | SettingsOverlay::FontPicker => Vec::new(),
    }
}

fn dismiss_overlay_impl(s: &mut App, tx: &mut Tx, which: SettingsOverlay) {
    match which {
        SettingsOverlay::AboutNotices => {
            tx.instant();
            pages::about::close_notices(s);
            if let Some(focus) = s.kernel.overlays.take_dismissed_focus(ABOUT_NOTICES_OVERLAY_ID) {
                tx.return_focus(focus, tx.focus_visible());
            }
        }
        SettingsOverlay::DevicePair => {
            let server = s.kernel.slots.get(&SETTINGS_PAGES).server.key.clone();
            pages::devices::dispatch(s, pages::devices::machine::Event::CancelPair { server }, tx);
            if let Some(focus) = s.kernel.overlays.take_dismissed_focus(DEVICE_PAIR_OVERLAY_ID) {
                tx.return_focus(focus, tx.focus_visible());
            }
        }
        SettingsOverlay::WorktreeDelete => {
            let attempt = match &s.kernel.slots.get(&SETTINGS_PAGES).worktrees.delete.phase {
                pages::worktrees::Phase::ConfirmingOne { attempt, .. }
                | pages::worktrees::Phase::ConfirmingMany { attempt, .. } => Some(*attempt),
                _ => None,
            };
            if let Some(attempt) = attempt {
                tx.instant();
                pages::worktrees::dispatch(s, pages::worktrees::Event::ConfirmCancelled { attempt });
            }
        }
        SettingsOverlay::GoUsage => { tx.instant(); pages::go_usage::close(s); }
        SettingsOverlay::ThemePicker => {
            tx.instant();
            pages::theme_picker::dispatch(s, pages::theme_picker::Event::Closed { restore_focus: true }, tx);
        }
        SettingsOverlay::FontPicker => {
            tx.instant();
            pages::font_picker::dismiss(s, tx);
        }
        SettingsOverlay::ProviderRemoval => pages::providers::step_accounts(s, pages::providers::Event::Cancel, tx),
    }
}

fn key_overlay_impl(s: &mut App, ev: &KeyEvent, tx: &mut Tx, which: SettingsOverlay) -> bool {
    match which {
        SettingsOverlay::GoUsage => pages::go_usage::key(s, ev, tx),
        SettingsOverlay::ThemePicker => pages::theme_picker::key(s, ev, tx),
        SettingsOverlay::FontPicker => pages::font_picker::key(s, ev, tx),
        SettingsOverlay::AboutNotices | SettingsOverlay::DevicePair | SettingsOverlay::WorktreeDelete | SettingsOverlay::ProviderRemoval => false,
    }
}

fn on_invalidate_impl(s: &mut App, kind: SettingsInvalidation<'_>) {
    match kind {
        SettingsInvalidation::ServerReconnected(server) => pages::extensions::on_server_reconnected(s, server),
        SettingsInvalidation::GoUsage(server) => pages::go_usage::invalidate(s, server),
        SettingsInvalidation::SkillUpdated(loc) => {
            pages::extensions::on_skill_updated(s);
            pages::project_extensions::on_updated(s, loc);
        }
        SettingsInvalidation::ConfigUpdated(loc) => {
            pages::extensions::on_config_updated(s);
            pages::project_extensions::on_updated(s, loc);
        }
        SettingsInvalidation::PluginUpdated(loc) => {
            pages::extensions::on_plugin_updated(s);
            pages::project_extensions::on_updated(s, loc);
        }
        SettingsInvalidation::DevicesUpdated => {
            pages::devices::on_event(s);
        }
    }
}

fn sync_appearance_fields_impl(s: &mut App) {
    let fields = pages::appearance::Fields::from(&s.settings);
    if let Some(pages) = s.kernel.slots.try_get_mut(&SETTINGS_PAGES) {
        pages.fonts = fields;
    }
}

fn plugin_server_row_impl(s: &App, p: &Pal, key: &str) -> Option<El> {
    let c = crate::plugin_host::contributed_servers(s).into_iter().find(|c| c.key == key)?;
    crate::plugin_host::server_row(s, p, &c)
}

fn plugin_page_view_impl(s: &App, p: &Pal, id: &str) -> Option<(String, String, El, Option<El>)> {
    let (title, description, body) = crate::plugin_host::settings_page(s, p, id)?;
    Some((title, description, body, crate::plugin_host::settings_page_actions(s, p, id)))
}

fn plugin_sections_for_page_impl(s: &App, p: &Pal, page_id: &str) -> Vec<El> {
    let mut sections = crate::plugin_host::settings_pages(s, p, page_id);
    if page_id == "general" {
        updater_fallback::maybe_push(s, p, &mut sections);
    }
    sections
}

fn about_info_impl(s: &App) -> AboutInfo {
    AboutInfo { version: crate::updater::display_version(s), other_contributors: about_other_contributors(s) }
}

fn spawn_job_impl(s: &mut App, job: SettingsJob) {
    let run = |s: &mut App, request| {
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        let guard = matches!(request, opencode_feature_settings::SettingsRequest::LoadAgentModels { .. })
            .then(pages::project::split_bridge::begin_agent_models_load);
        s.job_async(move |srv| async move {
            let reply = execute_request(&srv, request).await;
            Box::new(move |s: &mut App, tx: &mut Tx| {
                #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
                match reply {
                    opencode_feature_settings::SettingsReply::AgentModelsLoaded { key, snapshot } => {
                        pages::project::split_bridge::apply_agent_models_reply(s, key, snapshot, guard, tx);
                    }
                    other => apply_reply(s, other, tx),
                }
                #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
                apply_reply(s, reply, tx);
            }) as Apply
        });
    };
    match job {
        SettingsJob::ActiveServer(request) => run(s, request),
        SettingsJob::ForServer { server, request } => {
            crate::servers::runtime::with_server(s, &server, |s| run(s, request));
        }
    }
}

#[inline]
fn ready_module(s: &App) -> Option<SettingsModule> {
    s.kernel.slots.try_untracked(&SETTINGS_SPLIT)?.slot.value().copied()
}

/// True when the split loader has in-flight work or queued actions waiting for the chunk.
pub(crate) fn split_needs_poll(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SETTINGS_SPLIT).is_some_and(SettingsSplit::needs_poll)
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn wake_app(s: &App) {
    if let Some(waker) = rune::Tracked::untracked(&s.waker).as_ref() { waker(); }
}

fn begin_open_deferred(s: &mut App, page: pages::Page, server: Option<ServerKey>, return_focus: Option<String>) {
    let opening = !s.settings_open();
    let target_server = if opening {
        before_settings_open_app(s);
        Some(server.unwrap_or_else(|| crate::servers::runtime::desired(s)))
    } else {
        server
    };
    let (next_server, set_page) = {
        let pages = s.kernel.slots.untracked(&SETTINGS_PAGES);
        let next_server = target_server.filter(|next| pages.server.key != *next);
        let set_page = pages.page != page;
        (next_server, set_page)
    };
    if next_server.is_some() || set_page {
        let pages = s.kernel.slots.get_mut(&SETTINGS_PAGES);
        if let Some(target_server) = next_server {
            pages.server.key = target_server;
        }
        if set_page {
            pages.page = page;
        }
    }
    if opening {
        crate::start_location::cancel_pending_new_session(s);
        s.kernel.slots.get_mut(&SETTINGS_SCREEN).set_open(true);
        AppOverlays::on_overlay_opened(s, OVERLAY_ID, return_focus);
    }
}

fn enqueue_and_start(s: &mut App, action: PendingSettingsAction, mut tx: Option<&mut Tx>) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SETTINGS_SPLIT);
        st.pending.push_back(action);
        let prev_phase = st.phase;
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        let started = match tx.as_deref_mut() {
            Some(tx) if st.slot.is_idle() => st.slot.load(tx),
            Some(tx) if st.slot.is_failed() => st.slot.retry(tx),
            _ => false,
        };
        started || st.phase != prev_phase
    };
    if changed { s.kernel.slots.touch(&SETTINGS_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    drain_with_opt_tx(s, tx);
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if ready_module(s).is_some() { drain_with_opt_tx(s, tx); } else if changed { wake_app(s); }
}

fn drain_with_opt_tx(s: &mut App, tx: Option<&mut Tx>) {
    match tx {
        Some(tx) => { poll(s, tx); }
        None => { poll(s, &mut Tx::default()); }
    }
}

/// Ensures the settings module resolves synchronously on native and unsplit web builds when
/// callers flip `SETTINGS_SCREEN` open directly (e.g. session restore).
pub(crate) fn on_screen_opened_direct(s: &mut App) {
    if ready_module(s).is_some() { return; }
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SETTINGS_SPLIT);
        let was_idle = st.phase == LoadPhase::Idle;
        if was_idle {
            st.phase = LoadPhase::Requested;
            if st.slot.is_failed() {
                // Settled `Failed` slots have no armed wake timer, so resetting with a default
                // `Tx` returns the slot to `Idle` without dropping a timer cancellation; `poll`
                // then starts the one-shot reload with the real `Tx` clock.
                st.slot.reset(&mut Tx::default());
            }
        }
        was_idle
    };
    if changed { s.kernel.slots.touch(&SETTINGS_SPLIT); }
    #[cfg(not(all(target_arch = "wasm32", rune_wasm_split)))]
    { poll(s, &mut Tx::default()); }
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if changed && s.kernel.slots.try_untracked(&SETTINGS_SPLIT).is_some_and(|st| st.slot.is_idle()) {
        wake_app(s);
    }
}

/// Clears queued open/navigation actions and resets a pending load request when a caller closes
/// `SETTINGS_SCREEN` directly (e.g. project switcher), so an in-flight chunk load finishes
/// silently without reopening Settings.
pub(crate) fn on_screen_closed_direct(s: &mut App) {
    let Some(st) = s.kernel.slots.try_get_mut_untracked(&SETTINGS_SPLIT) else { return };
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    if let Some(m) = st.slot.value() { (m.on_settings_closed_agent_models)(); }
    let had_pending = !st.pending.is_empty();
    st.pending.clear();
    let was_requested = st.phase == LoadPhase::Requested;
    if was_requested { st.phase = LoadPhase::Idle; }
    if had_pending || was_requested { s.kernel.slots.touch(&SETTINGS_SPLIT); }
}

/// Drops per-server role-edit generation entries on window close once the `settings` chunk loaded.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub(super) fn on_close(s: &mut App) {
    if let Some(m) = ready_module(s) { (m.clear_role_edit_gens)(); }
}

/// Polls the split slot, starts a deferred load with a real `Tx`, and drains queued actions once ready.
pub(crate) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let is_open = s.settings_open();
    let (changed, became_ready, module, actions) = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SETTINGS_SPLIT);
        let mut changed = false;
        if (is_open || st.phase == LoadPhase::Requested) && st.slot.is_idle() {
            changed |= st.slot.load(tx);
        }
        changed |= st.slot.poll(tx);
        let module = st.slot.value().copied();
        let became_ready = module.is_some() && st.phase != LoadPhase::Initialized;
        if became_ready { st.phase = LoadPhase::Initialized; }
        let actions: Vec<PendingSettingsAction> = if module.is_some() {
            st.pending.drain(..).collect()
        } else {
            Vec::new()
        };
        (changed, became_ready, module, actions)
    };
    if changed || became_ready { s.kernel.slots.touch(&SETTINGS_SPLIT); }
    let Some(m) = module else { return changed; };
    if became_ready {
        // `finish_install` downcasts `&mut App` with a real `Tx` to enable `TRACK_ROLE_EDITS`.
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        if (m.finish_projects_install)(s, tx) { tx.instant(); }
        (m.sync_appearance_fields)(s);
        if actions.is_empty() && s.settings_open() {
            let current = s.kernel.slots.get(&SETTINGS_PAGES).page.clone();
            (m.show_page)(s, current);
        }
    }
    let drained = !actions.is_empty();
    let mut page_initialized = !became_ready;
    for action in actions {
        match action {
            PendingSettingsAction::OpenAt(pg) => {
                (m.open_settings_at)(s, pg);
                page_initialized = true;
            }
            PendingSettingsAction::OpenPage(pg) => {
                (m.open_settings_page)(s, pg, tx);
                page_initialized = true;
            }
            PendingSettingsAction::OpenOnServer { server, page: pg } => {
                (m.open_settings_on_server_tx)(s, server, pg, tx);
                page_initialized = true;
            }
            PendingSettingsAction::OpenFromToggle => {
                (m.open_settings_at)(s, pages::Page::General);
                on_toggle_settings_opened_app(s, tx);
                page_initialized = true;
            }
            PendingSettingsAction::EditProject(dir) => {
                (m.edit_project)(s, &dir, tx);
                page_initialized = true;
            }
            PendingSettingsAction::Reveal(entry) => {
                // `begin_open_deferred` already marked Settings open on `entry.page`, which would
                // make `search::reveal` skip both `open_settings_tx` and `pages::show_page` on the
                // first chunk load; run page-entry initialization once (preserving target server)
                // before replaying `reveal` so side effects like `LoadExtensions` and About
                // wordmark activation match an already-loaded open.
                if !page_initialized {
                    if let Some(server) = &entry.server {
                        (m.open_settings_on_server_tx)(s, server.clone(), entry.page.clone(), tx);
                    } else {
                        (m.open_settings_at)(s, entry.page.clone());
                    }
                    page_initialized = true;
                }
                (m.reveal_entry)(s, &entry, tx);
            }
        }
    }
    changed || became_ready || drained
}

pub(crate) fn poll_with(s: &mut App, f: impl FnOnce(SettingsModule, &mut App) -> bool) -> bool {
    ready_module(s).is_some_and(|m| f(m, s))
}

pub(crate) fn open_at(s: &mut App, pg: pages::Page) {
    if let Some(m) = ready_module(s) { (m.open_settings_at)(s, pg); return; }
    begin_open_deferred(s, pg.clone(), None, None);
    enqueue_and_start(s, PendingSettingsAction::OpenAt(pg), None);
}

pub(crate) fn open_page(s: &mut App, pg: pages::Page, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_settings_page)(s, pg, tx); return; }
    begin_open_deferred(s, pg.clone(), None, tx.focused().map(str::to_owned));
    enqueue_and_start(s, PendingSettingsAction::OpenPage(pg), Some(tx));
}

pub(crate) fn open_settings_on_server(s: &mut App, server: ServerKey, pg: pages::Page, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.open_settings_on_server_tx)(s, server, pg, tx); return; }
    begin_open_deferred(s, pg.clone(), Some(server.clone()), tx.focused().map(str::to_owned));
    enqueue_and_start(s, PendingSettingsAction::OpenOnServer { server, page: pg }, Some(tx));
}

pub(crate) fn edit_project_app(s: &mut App, dir: &str, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.edit_project)(s, dir, tx); return; }
    let pg = pages::Page::Project(dir.to_owned(), pages::project::Tab::General);
    begin_open_deferred(s, pg, None, tx.focused().map(str::to_owned));
    enqueue_and_start(s, PendingSettingsAction::EditProject(dir.to_owned()), Some(tx));
}

pub(crate) fn reveal_setting(s: &mut App, entry: search::Entry, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.reveal_entry)(s, &entry, tx); return; }
    begin_open_deferred(s, entry.page.clone(), entry.server.clone(), tx.focused().map(str::to_owned));
    enqueue_and_start(s, PendingSettingsAction::Reveal(Box::new(entry)), Some(tx));
}

fn cancel_pending_and_close_screen(s: &mut App) {
    on_screen_closed_direct(s);
    if s.window.is_settings() { return; }
    if s.settings_open() {
        crate::start_location::cancel_pending_new_session(s);
        s.kernel.slots.get_mut(&SETTINGS_SCREEN).set_open(false);
        AppOverlays::on_overlay_closed(s, OVERLAY_ID);
    }
}

pub(crate) fn close_app(s: &mut App) {
    if let Some(m) = ready_module(s) {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SETTINGS_SPLIT) { st.pending.clear(); }
        (m.close_settings)(s);
        return;
    }
    cancel_pending_and_close_screen(s);
}

pub(crate) fn back_to_app_app(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) {
        if let Some(st) = s.kernel.slots.try_get_mut_untracked(&SETTINGS_SPLIT) { st.pending.clear(); }
        (m.back_to_app)(s, tx);
        return;
    }
    if s.window.is_settings() { return; }
    cancel_pending_and_close_screen(s);
    restore_focus_after_settings_close_app(s, tx);
}

pub(crate) fn toggle_app(s: &mut App, tx: &mut Tx) {
    if let Some(m) = ready_module(s) { (m.toggle_settings)(s, tx); return; }
    tx.instant();
    if s.settings_open() { back_to_app_app(s, tx); return; }
    begin_open_deferred(s, pages::Page::General, None, tx.focused().map(str::to_owned));
    enqueue_and_start(s, PendingSettingsAction::OpenFromToggle, Some(tx));
}

pub(crate) fn key_app(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(m) = ready_module(s) { return (m.settings_key)(s, ev, tx); }
    if s.settings_open() && ev.key == Key::Escape {
        tx.instant();
        back_to_app_app(s, tx);
        return true;
    }
    false
}

pub(crate) fn render_overlay(s: &App, cx: &mut Cx<App>, which: SettingsOverlay) -> Vec<El> {
    ready_module(s).map_or_else(Vec::new, |m| (m.render_overlay)(s, &crate::palette::pal(s.dark(cx)), cx, which))
}
pub(crate) fn dismiss_overlay(s: &mut App, tx: &mut Tx, which: SettingsOverlay) {
    if let Some(m) = ready_module(s) { (m.dismiss_overlay)(s, tx, which); }
}
pub(crate) fn key_overlay(s: &mut App, ev: &KeyEvent, tx: &mut Tx, which: SettingsOverlay) -> bool {
    ready_module(s).is_some_and(|m| (m.key_overlay)(s, ev, tx, which))
}
pub(crate) fn on_invalidate(s: &mut App, kind: SettingsInvalidation<'_>) {
    if let Some(m) = ready_module(s) { (m.on_invalidate)(s, kind); }
}
pub(crate) fn sync_appearance_fields(s: &mut App) {
    if let Some(m) = ready_module(s) { (m.sync_appearance_fields)(s); }
}
pub(super) fn plugin_server_row(s: &App, p: &Pal, key: &str) -> Option<El> {
    ready_module(s).and_then(|m| (m.plugin_server_row)(s, p, key))
}
pub(super) fn plugin_page_view(s: &App, p: &Pal, id: &str) -> Option<(String, String, El, Option<El>)> {
    ready_module(s).and_then(|m| (m.plugin_page_view)(s, p, id))
}
pub(super) fn plugin_sections_for_page(s: &App, p: &Pal, page_id: &str) -> Vec<El> {
    ready_module(s).map_or_else(Vec::new, |m| (m.plugin_sections_for_page)(s, p, page_id))
}
pub(super) fn gui_plugin_rows(s: &App, p: &Pal) -> Vec<GuiPluginRow> {
    ready_module(s).map_or_else(Vec::new, |m| (m.gui_plugin_rows)(s, p))
}
pub(super) fn plugin_extensions_section(s: &App, p: &Pal) -> Option<El> {
    ready_module(s).and_then(|m| (m.plugin_extensions_section)(s, p))
}
pub(super) fn developer_section(s: &App, p: &Pal) -> Option<El> {
    ready_module(s).and_then(|m| (m.developer_section)(s, p))
}
pub(super) fn about_info(s: &App) -> AboutInfo {
    ready_module(s).map_or_else(|| AboutInfo { version: String::new(), other_contributors: 0 }, |m| (m.about_info)(s))
}
pub(super) fn on_wordmark_tick(s: &App, now: f64, letters: &str) {
    if let Some(m) = ready_module(s) { (m.on_wordmark_tick)(now, letters); }
}
pub(super) fn mcp_row_trailing(s: &App, p: &Pal, dir: &str, server: &McpServer) -> El {
    ready_module(s).map_or_else(el, |m| (m.mcp_row_trailing)(s, p, dir, server))
}
pub(super) fn spawn_job(s: &mut App, job: SettingsJob) {
    if let Some(m) = ready_module(s) { (m.spawn_job)(s, job); }
}
pub(crate) fn reveal_of_app(s: &App, target: &str) -> Option<bool> {
    ready_module(s).and_then(|m| (m.reveal_of)(s, target))
}
pub(crate) fn reveal_stamp_app(s: &App) -> Option<(&str, bool)> {
    ready_module(s).and_then(|m| (m.reveal_stamp)(s))
}
pub(crate) fn revealed_target_app(s: &App) -> Option<&str> {
    ready_module(s).and_then(|m| (m.revealed_target)(s))
}

/// Renders the Settings screen through [`LazyView`], showing a themed `oc-2` surface skeleton
/// while the `settings` chunk downloads and a reload or retry prompt on failure.
pub(crate) fn render_page_lazy(s: &App, p: &Pal, settings_sz: (f32, f32)) -> El {
    let split = s.kernel.slots.get(&SETTINGS_SPLIT);
    // Once loaded, `shell::view` renders its own `"settings"` region labelled "Settings";
    // skip the outer region wrapper so screen readers do not announce "Settings, grouping" twice.
    let mut lazy = LazyView::new(&split.slot)
        .placeholder(|| loading_skeleton(p, settings_sz))
        .failed(|err| failed_view(p, err))
        .ready(|m| (m.render_page)(s, p, settings_sz));
    if split.slot.value().is_none() {
        lazy = lazy
            .region("settings-split-region", t!("command.category.settings"))
            .region_role("group");
    }
    lazy.finish().w_full().h_full().grow(1.0).shrink().min_h(0.0)
}

fn skeleton_bar(p: &Pal, w: f32, h: f32, alpha: f32) -> El {
    el().w(w).h(h).radius(4.0).fill(p.border_muted.alpha(alpha))
}

fn loading_skeleton(p: &Pal, (width, _): (f32, f32)) -> El {
    let card = col().w_full().padding(20.0).gap(16.0).radius(8.0).fill(p.layer1).border(0.5, p.border_muted)
        .child(skeleton_bar(p, 180.0, 12.0, 0.9))
        .child(skeleton_bar(p, 320.0, 10.0, 0.55))
        .child(skeleton_bar(p, 260.0, 10.0, 0.45));
    let content = col().key("settings-skeleton-content").grow(1.0).shrink().min_w(0.0).max_w(720.0).gap(16.0)
        .child(skeleton_bar(p, 120.0, 14.0, 0.85))
        .child(card.clone())
        .child(card);
    if width > 0.0 && width < 800.0 {
        return col().key("settings-skeleton").w_full().h_full().padding(16.0).gap(16.0).fill(p.bg_base)
            .child(skeleton_bar(p, 160.0, 28.0, 0.7))
            .child(content);
    }
    let rail = col().key("settings-skeleton-rail").w(240.0).gap(10.0)
        .child(skeleton_bar(p, 228.0, 28.0, 0.7))
        .child(skeleton_bar(p, 140.0, 12.0, 0.6))
        .child(skeleton_bar(p, 160.0, 12.0, 0.5))
        .child(skeleton_bar(p, 120.0, 12.0, 0.45))
        .child(skeleton_bar(p, 150.0, 12.0, 0.4));
    row().key("settings-skeleton").w_full().h_full().justify_center().px(24.0).pt(32.0).fill(p.bg_base)
        .child(row().w_full().max_w(1056.0 - 48.0).items_start().gap(28.0).child(rail).child(content))
}

fn failed_view(p: &Pal, err: &LazyError<SplitError>) -> El {
    let stale = matches!(err, LazyError::Load(SplitError::Stale { .. }));
    let title = if stale { "A new version is available" } else { "Couldn't load Settings" };
    let detail = if stale {
        "Reload the page to open Settings with the latest build."
    } else if matches!(err, LazyError::TimedOut) {
        "Loading Settings timed out. Check your connection and try again."
    } else {
        "Check your connection and try again."
    };
    let k = &kit(p);
    let primary = if stale {
        widgets::button(t!("rune.plugins.reload"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); if !reload_browser_page() { retry_load(s, tx); } })
            .build(k)
            .key("settings-split-reload")
    } else {
        widgets::button(t!("common.retry"), ButtonVariant::Contrast)
            .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); retry_load(s, tx); })
            .build(k)
            .key("settings-split-retry")
    };
    let close = widgets::button(t!("common.close"), ButtonVariant::Neutral)
        .on_press(|s: &mut App, tx: &mut Tx| { tx.instant(); back_to_app_app(s, tx); })
        .build(k)
        .key("settings-split-close");
    col().key("settings-split-failed").w_full().h_full().center().padding(24.0).fill(p.bg_base).child(
        col().w_full().max_w(380.0).padding(20.0).gap(12.0).radius(10.0).fill(p.layer1).border(0.5, p.border_muted)
            .child(text(title).font(widgets::BODY_MED).color(p.text).wrap().w_full())
            .child(text(detail).font(widgets::BODY).color(p.muted).wrap().w_full())
            .child(row().gap(8.0).pt(4.0).child(primary).child(close)),
    )
}

fn retry_load(s: &mut App, tx: &mut Tx) {
    let changed = {
        let st = s.kernel.slots.get_or_default_mut_untracked(&SETTINGS_SPLIT);
        if st.phase == LoadPhase::Idle { st.phase = LoadPhase::Requested; }
        st.slot.retry(tx)
    };
    if changed { s.kernel.slots.touch(&SETTINGS_SPLIT); }
    if ready_module(s).is_some() { poll(s, tx); }
}
