//! `PluginHost`: plugins as PsychoScript (CommonJS JavaScript) source and a `plugin.toml` against
//! the engine-agnostic contract (`opencode-plugin-spec`), run on `rune-psychoscript`, one VM per plugin half.
//!
//! - **Two hosts.** A window's [`PluginHost`] (`WindowPluginHost`) runs every plugin's window
//!   half, `init.js`; the process's `AppPluginHost` ([`app_half`]) runs each `app.js` once,
//!   polled once per tick whatever the number of windows.
//! - **Loading** ([`runtime::boot`], [`sources`]): the built-ins are compiled into the binary (a
//!   debug build runs them from the repository, so saving one reloads it); `--plugin-dir`,
//!   overrides and installed plugins come from their folders, and one from outside the app waits
//!   for a one-time OK ([`trust`]) keyed by its files' SHA-256.
//! - **Lifecycle** ([`runtime::lifecycle`]): `drive`, `reload`, `poll`, and `toggle`.
//! - **Contributions** reach the app's surfaces ([`surfaces`], [`contrib`], [`panels`],
//!   [`commands`], [`ui::view`]).
//! - **Rendering** ([`surfaces`]): each contribution's render is memoized on the script's
//!   version, its props, the theme and a stamp of what it read last time ([`cx::Dep`]); an
//!   unchanged frame enters no VM.
//! - **Host-kept state** ([`bridge::shared`]): each plugin's stores, what the app knows that
//!   plugins ask about, and their images; processes (`opencode_plugin_runtime::process`) and background work ([`tasks`])
//!   off the app's thread; icons and strings interned for Rune's `&'static` data ([`icons`]).

pub mod aux_windows;
mod feature;
pub(crate) mod bridge;
pub mod message_display;
pub mod native;
pub(crate) mod runtime;
mod scopes;
pub mod services;
pub(crate) mod ui;

pub use opencode_plugin_runtime::{catalogs, flyout, icons, images, machines, tasks};

pub use bridge::{commands, console, cx, project_request, requests, server_sources, servers, stores};
pub(crate) use bridge::contrib;
pub use runtime::{app_half, sources, trust};
#[cfg(not(target_arch = "wasm32"))]
pub use runtime::types;
pub(crate) use runtime::{dormant, memory, plugin, vm};
pub use ui::{panels, surfaces};
pub(crate) use ui::editors;

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::rc::Rc;

use rune::Tx;
use rune_psychoscript::Data;

pub use catalogs::Catalogs;
pub use commands::{SlashRun, commands, key, run_command, run_slash, run_slash_then, slash_commands};
pub use contrib::{
    code_block_actions, mcp_call, mcp_tools, mcp_tools_generation, menubar_items_in, open_link, run_menu_item,
    run_menubar, server_menu_items, settings_search,
};
#[cfg(not(target_arch = "wasm32"))]
pub(crate) use feature::notify_updater_state_changed;
pub use flyout::{Flyout, FlyoutEvent, Overlay};
#[cfg(not(target_arch = "wasm32"))]
pub use machines::HotEffect;
pub use machines::{Hot, Life, LifeEffect, LifeEvent, LiveVm, Trust, TrustEffect, TrustEvent};
pub use plugin::{Half, Plugin};
pub use runtime::boot::{boot_builtin, doze_owed, ensure_plugin_running, first_frame, setup};
#[cfg(not(target_arch = "wasm32"))] pub use runtime::lifecycle::dispose_window;
pub(crate) use runtime::sidecar::{
    on_plugins_updated as on_sidecar_plugins_updated,
    retry_if_failed as retry_sidecar_plugins_if_failed,
};
pub use runtime::lifecycle::{drive, fire_named, poll, reload_plugin, toggle};
pub use servers::{
    ServerRec, all as contributed_servers, authenticating as server_authenticating, changed as servers_changed,
    connect as connect_server, cover as server_cover, row as server_row, stage as servers_stage,
};
pub use message_display::{edit_for as message_display_edit, version as message_display_version};
pub use sources::{Origin, Tier};
#[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
pub use surfaces::dialog_card;
pub use surfaces::{
    WindowSlotRender, dialog_view_in, draft_composer_after_slots, file_viewer, has_live_settings_section, has_running_slot, has_slot,
    home_main_slots, message_footer_slots, message_footer_version, message_menu_slots, pill_views, popover_view,
    settings_page, settings_page_actions, settings_page_icon, settings_page_ids, settings_page_key,
    settings_page_title, settings_pages, sidebar_footer_slots, sidebar_header_slots, sidebar_items, sidebar_section_slots, slot_with_orders, titlebar_items,
    invalidate_perf_window_slots, window_overlay_slots, window_slot,
};
pub(crate) use surfaces::WINDOW_SLOT_REGIONS;
pub use trust::dialog as trust_dialog;
pub use ui::slots::{composer_before_slots, composer_toolbar_slots, draft_pill_views, location_menu_slots, panel_end_slots, panel_end_slots_version, panel_new_list_slots, panel_new_slots};
pub use ui::view::settings_section;

use crate::App;

thread_local! {
    static EPOCH: Cell<u64> = const { Cell::new(0) };
    /// Bumped whenever a plugin registers/removes a host signal or toggles a plugin editor's focus
    /// through interior mutability, allowing `PLUGIN_WATCHED_STAMP` to fast-path in O(1).
    static SIGNAL_EPOCH: Cell<u64> = const { Cell::new(0) };
}

/// Notes that something every plugin surface may show changed outside a render.
pub fn bump() {
    EPOCH.set(EPOCH.get().wrapping_add(1));
}

pub fn epoch() -> u64 {
    EPOCH.get()
}

/// Notes that a plugin registered/removed a watched signal or mutated plugin-editor focus.
pub fn bump_signal_epoch() {
    SIGNAL_EPOCH.set(SIGNAL_EPOCH.get().wrapping_add(1));
}

/// Current signal/editor-focus registration epoch on the UI thread.
pub fn signal_epoch() -> u64 {
    SIGNAL_EPOCH.get()
}

pub(crate) use scopes::{
    SurfaceScope, bump_all_scopes, bump_contribution, bump_for_plugin, bump_scope, bump_window_slots,
    note_vm_entry, scope_epoch, slot_scope_epoch, surface_epoch_for_key, window_slots_epoch,
    with_surface_version_cache,
};
pub use scopes::{
    composer_surfaces_version, header_surfaces_version, session_surfaces_version,
    sidebar_surfaces_version, surfaces_version, titlebar_surfaces_version,
};

/// The plugin dialog on screen.
pub struct OpenDialog {
    pub plugin: Rc<str>,
    pub id: String,
    pub data: Data,
}

/// A plugin's numbers for `Diagnostics:Metrics` and the console.
pub struct PluginMetrics {
    pub memory_kb: f64,
    pub render_us: f64,
    pub memo_hit_rate: f64,
}

/// The pane's display scale while a panel renders (`PanelViewCtx.env_scale`), defaulting to `1.0`.
pub(crate) struct PanelScale(Cell<f32>);

impl Default for PanelScale {
    fn default() -> Self {
        Self(Cell::new(1.0))
    }
}

impl PanelScale {
    pub(crate) fn get(&self) -> f32 {
        self.0.get()
    }

    pub(crate) fn replace(&self, scale: f32) -> f32 {
        self.0.replace(scale)
    }
}

/// Model-picker inline annotations (`"{providerId}:{modelId}" -> (label, critical, left_usd)`) from one plugin.
pub(crate) type ModelBadgeMap = HashMap<String, (String, bool, Option<f64>)>;

/// The window's plugin host (`WindowPluginHost`).
#[derive(Default)]
pub struct PluginHost {
    pub list: Vec<Plugin>,
    /// The plugins turned off in Settings › Plugins.
    disabled: BTreeSet<String>,
    /// Whether plugin enabled/disabled overrides have been loaded from storage (or the boot packet).
    records_known: bool,
    /// Plugins from outside the app the user OKed: plugin id → the SHA-256 of their files.
    trusted: BTreeMap<String, String>,
    pub(crate) shared: bridge::shared::Shared,
    /// Contributed servers whose health check is on its way.
    checking: HashSet<String>,
    /// The window's page visits, for server covers' one sign-in offer per visit.
    pub cover_visit: servers::CoverVisit,
    /// Where booting this window's plugins stands (unstarted, or started with folder scan,
    /// deferred built-ins, and after-frame doze latch).
    boot: runtime::boot::Boot,
    /// Single-flight `wasm32` pacing state for deferred post-first-frame plugin startup.
    #[cfg(target_arch = "wasm32")]
    pub(crate) page_later: runtime::boot::PageLater,
    /// Per-plugin cold-wake queues and loading event buffers for `Life::Loading` plugins on `wasm32`.
    #[cfg(target_arch = "wasm32")]
    pub(crate) pending_wakes: runtime::psbc_web::PendingQueues,
    /// Bundled plugins adopted by `PageLater` solely to capture a missing/stale dormant record on
    /// `wasm32`, put back to sleep once their async `.psbcpack` load finishes.
    #[cfg(target_arch = "wasm32")]
    pub(crate) sleep_after_record: BTreeSet<String>,
    /// The built-ins waiting for their first use, and their records.
    pub dormant: dormant::Dormant,
    /// Plugins whose start ran out of time, waiting for their one restart.
    pub(crate) restarts: runtime::lifecycle::Restarts,
    /// Per-plugin model-picker row annotations (`Models:SetBadges`), keyed by plugin id and tagged
    /// with the VM id that set them so reload/stop drops stale entries.
    pub(crate) model_badges: BTreeMap<String, (u64, ModelBadgeMap)>,
    /// Per-plugin OpenCode Go usage windows for the model picker header (`Models:SetGoUsage`).
    pub(crate) go_usage: BTreeMap<String, (u64, opencode_pickers::GoUsage)>,
    pub overlay: Overlay,
    pub dialog: Option<OpenDialog>,
    /// The titlebar item the pointer is over, whose pill opens to show its label.
    pub titlebar_hover: Option<&'static str>,
    /// The titlebar item holding keyboard focus; non-popover pills open to show their label.
    pub titlebar_focus: Option<String>,
    /// Titlebar item keys known to back a plugin popover (expanded by popover state, not focus).
    pub(crate) titlebar_popovers: BTreeSet<&'static str>,
    /// The window lost the system's focus (`ctx.FocusChanged`); a new window has it.
    pub window_blurred: Cell<bool>,
    pub editors: editors::Editors,
    /// The window's waker, for process output and finished work.
    pub waker: Option<rune::Waker>,
    /// Incremented on every invocation of the wrapped plugin `waker` so `PluginPollState` wakes
    /// from quiescence in O(1) on background completions, processes, sockets, and watchers.
    pub(crate) wake_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Incremented on media (`images`/`videos`/`audio`) wakes so media decodes wake the window
    /// and media poll without bumping `wake_seq` (which breaks JS VM quiescence).
    pub(crate) media_wake_seq: std::sync::Arc<std::sync::atomic::AtomicU64>,
    /// Last `media_wake_seq` observed when `lifecycle::poll` polled media stores.
    pub(crate) last_media_wake_seq: Cell<u64>,
    /// The appearance the last surface rendered in.
    pub dark: Cell<bool>,
    /// The pointer's heading over a popover's flyout rows, and where their open list is.
    pub aim: flyout::Aim,
    /// The debug bar's FOCUS: every control draws its keyboard focus ring.
    pub force_focus: bool,
    /// A UI entry without a transaction asked for something: the next poll carries it out.
    pub asked: Cell<bool>,
    /// Actions plugins queued for this window during a VM entry, carried out by `requests::carry_out`.
    pub(crate) pending_requests: RefCell<Vec<(Rc<str>, cx::Request)>>,
    /// Per-window memo cache for reactive command flags (`cx::answer`).
    pub(crate) command_answers: RefCell<HashMap<String, cx::Answer>>,
    /// Per-window memo cache for panel listing callbacks (`panels::answer`).
    pub(crate) panel_answers: RefCell<HashMap<panels::AnswerKey, panels::AnswerEntry>>,
    /// Per-window memo cache for instance panel tab lists (`panels::listed`).
    pub(crate) panel_listed: RefCell<HashMap<panels::ListedKey, panels::Listed>>,
    /// Per-window memo cache for `AddTitlebarItem` `show()` answers (`surfaces::titlebar_pills`).
    pub(crate) titlebar_answers: RefCell<surfaces::TitlebarAnswerCache>,
    /// `(contrib_epoch, plugins_ver, vms)` gate and fingerprint for listed titlebar-item plugins
    /// and VM ids: skips rescanning while neither epoch moved and prunes stale entries when `vms` moves.
    pub(crate) titlebar_vms: Cell<(u64, u64, u64)>,
    /// Per-window memo cache for `AddComposerPill` `show()` answers (`surfaces::pill_views`).
    pub(crate) pill_answers: RefCell<surfaces::PillAnswerCache>,
    /// `(contrib_epoch, plugins_ver, vms)` gate and fingerprint for listed composer-pill plugins
    /// and VM ids: skips rescanning while neither epoch moved and prunes stale entries when `vms` moves.
    pub(crate) pill_vms: Cell<(u64, u64, u64)>,
    /// Per-window cache of each session's last step with token usage (`services::session`).
    pub(crate) last_usage: RefCell<HashMap<String, services::CachedUsage>>,
    /// Per-window bounded 8-server LRU `Sessions.Changed` / `Dep::Sessions` sweep cache shared across VMs.
    pub(crate) session_sweep: RefCell<services::CachedSessionSweep>,
    /// Display scale of the panel currently rendering (`ui.terminalSurface`, `ui.browserSurface`).
    pub(crate) panel_scale: PanelScale,
    /// Logical width of the panel currently rendering (`PanelViewCtx.pane_size.0`); `0.0` outside a render.
    pub(crate) panel_width: Cell<f32>,
    /// Last rendered width of `ui.panelSidebar`, so keyboard/button toggles outside a render know
    /// whether the active panel sidebar is in single-pane mode.
    pub(crate) last_sidebar_panel_w: Cell<f32>,
    /// Per-surface 32 px bucketed `(width, height)` while a pane/sidebar divider drag is active (bounded).
    pub(crate) panel_drag_sizes: RefCell<HashMap<String, (i64, i64)>>,
    /// Last idle/bucketed `app.side_width(laid_w)` across active horizontal divider drags for `Dep::SideWidth`.
    pub(crate) drag_side_width: Cell<Option<f32>>,
    /// In-flight MCP tool calls owned by this window's plugin VMs, with their deadlines.
    pub(crate) mcp_calls: RefCell<HashMap<u64, (opencode_kit::client_mcp::McpCall, rune::time::Instant)>>,
    /// Next MCP tool call id for this window.
    pub(crate) next_mcp_call: Cell<u64>,
    /// Server events plugins listen for, waiting for the next poll: `(server_id, ty, data)`.
    events: RefCell<Vec<(String, String, std::sync::Arc<serde_json::Value>)>>,
    watcher: Option<runtime::hot::Watcher>,
    /// Surface renders that ran a script, and those a memo answered, for the metrics.
    pub renders: Cell<u64>,
    pub hits: Cell<u64>,
    /// A plugin's `Layout:OpenProject` waiting for its server, and the last request's attempt.
    pub project: project_request::State,
    pub project_attempt: rune::machine::Attempt,
    /// The poll clock of the last poll.
    clock: Cell<f64>,
    /// The epoch the registries read off the app's state were last mirrored at.
    synced: Cell<u64>,
    /// Last `services::store::generation()` observed at the end of `lifecycle::poll`.
    last_store_gen: Cell<u64>,
    /// `--plugin-metrics`: each plugin's (VM calls, renders) and the surfaces' (hits, misses) at the mark.
    baseline: RefCell<Vec<(String, (u64, u64))>>,
    mark_hits: Cell<(u64, u64)>,
}

impl PluginHost {
    /// Installs `waker` wrapped with `self.wake_seq` for VMs/processes/watchers/sockets and
    /// returns a separate media waker bumping `self.media_wake_seq` without waking JS VMs.
    pub(crate) fn set_waker(&mut self, waker: rune::Waker) -> rune::Waker {
        let seq = std::sync::Arc::clone(&self.wake_seq);
        let vm_inner = std::sync::Arc::clone(&waker);
        self.waker = Some(std::sync::Arc::new(move || {
            seq.fetch_add(1, std::sync::atomic::Ordering::Release);
            vm_inner();
        }));
        let media_seq = std::sync::Arc::clone(&self.media_wake_seq);
        std::sync::Arc::new(move || {
            media_seq.fetch_add(1, std::sync::atomic::Ordering::Release);
            waker();
        })
    }

    /// Whether a plugin dialog is open.
    pub fn dialog_open(&self) -> bool {
        self.dialog.is_some()
    }

    /// The short inline annotation any plugin attached to model `key` (`"{providerId}:{modelId}"`).
    /// Prefers a critical badge when multiple plugins annotate the same model.
    pub fn model_badge(&self, key: &str) -> Option<(String, bool)> {
        let mut fallback: Option<(String, bool)> = None;
        for (_, badges) in self.model_badges.values() {
            if let Some((label, critical, _)) = badges.get(key) {
                if *critical {
                    return Some((label.clone(), true));
                }
                if fallback.is_none() {
                    fallback = Some((label.clone(), false));
                }
            }
        }
        fallback
    }

    /// Lowest remaining budget in US dollars reported by plugins for model `key` (`provider:model`).
    pub fn model_budget_left(&self, key: &str) -> Option<f64> {
        let mut lowest: Option<f64> = None;
        for (_, badges) in self.model_badges.values() {
            if let Some((_, _, Some(left))) = badges.get(key) {
                lowest = Some(lowest.map_or(*left, |cur| cur.min(*left)));
            }
        }
        lowest
    }

    /// Replaces `plugin`'s inline model-picker badges (an empty map clears them).
    pub fn set_model_badges(&mut self, plugin: &str, vm: u64, badges: ModelBadgeMap) {
        if badges.is_empty() {
            self.model_badges.remove(plugin);
        } else {
            self.model_badges.insert(plugin.to_owned(), (vm, badges));
        }
    }

    /// Active OpenCode Go usage windows published for the model picker header (`Models:SetGoUsage`).
    pub fn go_usage(&self) -> Option<opencode_pickers::GoUsage> {
        self.go_usage.values().next().map(|(_, go)| *go)
    }

    /// Replaces `plugin`'s OpenCode Go usage windows (`None` clears them).
    pub fn set_go_usage(&mut self, plugin: &str, vm: u64, go: Option<opencode_pickers::GoUsage>) {
        match go {
            Some(go) => { self.go_usage.insert(plugin.to_owned(), (vm, go)); }
            None => { self.go_usage.remove(plugin); }
        }
    }

    /// Drops `plugin`'s model badges and Go usage unless they were written by `keep_vm`.
    pub fn clear_model_badges(&mut self, plugin: &str, keep_vm: Option<u64>) {
        if self.model_badges.get(plugin).is_some_and(|(vm, _)| Some(*vm) != keep_vm) { self.model_badges.remove(plugin); }
        if self.go_usage.get(plugin).is_some_and(|(vm, _)| Some(*vm) != keep_vm) { self.go_usage.remove(plugin); }
        if !self.model_badges.contains_key(plugin) && !self.go_usage.contains_key(plugin) { self.dormant.clear_badge_scope(plugin); }
    }

    pub fn half(&self, id: &str) -> Option<&Rc<Half>> {
        self.list.iter().find(|p| &*p.half.id == id).map(|p| &p.half)
    }

    pub fn find(&self, id: &str) -> Option<usize> {
        self.list.iter().position(|p| p.manifest.id == id)
    }

    /// Whether `id` is a live, genuinely bundled built-in plugin (`Tier::Bundled`, never a user,
    /// override, or dev plugin shadowing a built-in ID).
    pub fn is_builtin_plugin(&self, id: &str) -> bool {
        self.list.iter().any(|p| p.half.is_builtin(id) && p.running())
    }

    /// Whether `id` is a live bundled built-in plugin or its explicit `plugins-override/` replacement.
    pub fn is_builtin_or_override_plugin(&self, id: &str) -> bool {
        self.list.iter().any(|p| p.half.is_builtin_or_override(id) && p.running())
    }

    /// Whether plugin enabled/disabled overrides have been loaded from storage (or the boot packet).
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    pub fn records_known(&self) -> bool {
        self.records_known
    }

    pub fn record_key<'a>(&self, id: &'a str) -> std::borrow::Cow<'a, str> { opencode_plugin_runtime::sources::record_key(id, self.list.iter().find(|p| p.manifest.id == id).and_then(|p| p.half.server.as_deref())) }
    pub fn store_key<'a>(&self, id: &'a str) -> std::borrow::Cow<'a, str> { opencode_plugin_runtime::sources::secret_owner(id, self.list.iter().find(|p| p.manifest.id == id).and_then(|p| p.half.server.as_deref())) }
    /// Whether the user explicitly disabled plugin id.
    pub fn is_disabled(&self, id: &str) -> bool {
        self.disabled.contains(self.record_key(id).as_ref())
    }

    /// Whether plugin `id` is still queued in deferred post-first-frame boot (`boot.later`).
    pub fn is_deferred(&self, id: &str) -> bool {
        self.boot.later().iter().any(|f| f.manifest.id == id)
    }

    /// Whether plugin `id` is running, dormant (ready to wake on first use), or a bundled
    /// built-in queued for deferred boot and not disabled by the user.
    pub fn plugin_available(&self, id: &str) -> bool {
        if let Some(p) = self.list.iter().find(|p| p.manifest.id == id) {
            return p.life.listed();
        }
        !self.disabled.contains(id)
            && self
                .boot
                .later()
                .iter()
                .any(|f| f.manifest.id == id && f.tier == Tier::Bundled && f.error.is_none())
    }

    /// The running plugins.
    pub fn running(&self) -> impl Iterator<Item = (usize, &Plugin)> {
        self.list.iter().enumerate().filter(|(_, p)| p.running())
    }

    /// The plugins whose contributions are listed: the running ones, and the dormant ones from their
    /// records (`dormant`), whose functions are none until they start.
    pub fn listed(&self) -> impl Iterator<Item = (usize, &Plugin)> {
        self.list.iter().enumerate().filter(|(_, p)| p.life.listed())
    }

    pub fn metrics(&self, id: &str) -> Option<PluginMetrics> {
        let script = self.list.iter().find(|p| p.manifest.id == id)?.script()?;
        let m = script.metrics();
        let calls = m.renders.max(1) as f64;
        Some(PluginMetrics {
            memory_kb: script.memory() as f64 / 1024.0,
            render_us: m.vm_time.as_secs_f64() * 1e6 / m.vm_calls.max(1) as f64,
            memo_hit_rate: self.hits.get() as f64 / (self.hits.get() as f64 + calls),
        })
    }
}

/// The composer picker `kind` is opening: wakes or adopts any built-in listening to
/// `Composer.PickerChanged` and fires it synchronously in this same turn so plugin-provided
/// picker annotations and refreshes run with zero frame delay.
pub fn notify_picker_opening(app: &mut App, kind: crate::pickers::Kind, tx: &mut Tx) {
    notify_picker_inner(app, kind, false, tx);
}

/// Completes picker notification after deferred boot finishes when a picker opened before
/// stage B storage was ready: fires only on plugins that just started, avoiding duplicate
/// delivery to plugins already notified by [`notify_picker_opening`].
pub(crate) fn notify_picker_after_boot(app: &mut App, kind: crate::pickers::Kind, tx: &mut Tx) {
    notify_picker_inner(app, kind, true, tx);
}

fn notify_picker_inner(app: &mut App, kind: crate::pickers::Kind, only_new: bool, tx: &mut Tx) {
    use std::hash::{Hash, Hasher};
    const SIGNAL: &str = "Composer.PickerChanged";
    let already_running: HashSet<String> = if only_new {
        app.plugins.running().map(|(_, p)| p.manifest.id.clone()).collect()
    } else {
        HashSet::new()
    };
    dormant::prune_mismatched_badges(app);
    runtime::boot::doze_owed(app);
    runtime::boot::adopt_later_signal(app, SIGNAL);
    dormant::wake_signal(app, SIGNAL);
    let key = kind.key();
    let payload = Data::String(key.to_owned());
    let mut h = std::hash::DefaultHasher::new();
    Some(key).hash(&mut h);
    let seen_v = h.finish();
    let mut fired = false;
    for i in 0..app.plugins.list.len() {
        let Some(vm) = app.plugins.list[i].script().and_then(LiveVm::vm_id) else { continue };
        if only_new && already_running.contains(&app.plugins.list[i].manifest.id) {
            continue;
        }
        let has_signal = app.plugins.list[i].half.has_signal(vm, SIGNAL);
        if !has_signal {
            continue;
        }
        app.plugins.list[i].half.seen.borrow_mut().insert(SIGNAL.to_owned(), seen_v);
        fired |= fire_named(app, i, SIGNAL, payload.clone());
    }
    if fired {
        requests::carry_out(app, tx);
    }
}

fn has_running_listener(app: &App, ty: &str) -> bool {
    rune::Tracked::untracked(&app.plugins)
        .running()
        .any(|(_, p)| p.half.events.borrow().iter().any(|(_, prefix, _, _)| ty.starts_with(prefix.as_str())))
}

/// Offloads dropping a uniquely owned large JSON event payload off the UI thread.
pub(crate) fn drop_arc_value_off_ui(val: std::sync::Arc<serde_json::Value>) {
    const LARGE_VALUE_DROP_BYTES: usize = 16 * 1024;
    if let Some(inner) = std::sync::Arc::into_inner(val)
        && opencode_kit::json::value_heap_bytes_capped(&inner, LARGE_VALUE_DROP_BYTES)
            >= LARGE_VALUE_DROP_BYTES
    {
        opencode_ui::drop_off_ui(inner);
    }
}

#[inline]
fn server_id_str(key: &opencode_kit::servers::ServerKey) -> &str {
    if key.is_sidecar() { opencode_kit::servers::ServerScope::LOCAL } else { key.as_str() }
}

/// Whether a currently running plugin registered a matching listener for `ty` on the checked-out
/// server (`Some("*")`, exact server match, or default window server match).
pub fn has_running_listener_for_active_server(app: &App, ty: &str) -> bool {
    has_running_listener_for_server(app, crate::servers::runtime::active(app), ty)
}

fn has_running_listener_for_server(
    app: &App,
    target: &opencode_kit::servers::ServerKey,
    ty: &str,
) -> bool {
    if !has_running_listener(app, ty) {
        return false;
    }
    let desired = crate::servers::runtime::desired(app);
    let srv = server_id_str(target);
    let is_window_srv = srv == server_id_str(&desired);
    rune::Tracked::untracked(&app.plugins).running().any(|(_, p)| {
        p.half.events.borrow().iter().any(|(_, prefix, server, _)| {
            ty.starts_with(prefix.as_str())
                && match server.as_deref() {
                    Some("*") => true,
                    Some(f) => f == srv,
                    None => is_window_srv,
                }
        })
    })
}

/// Whether any dormant plugin or a currently running plugin listening on the checked-out server
/// subscribes to server event `ty`.
pub fn wants_event_for_active_server(app: &App, ty: &str) -> bool {
    #[cfg(target_arch = "wasm32")]
    if runtime::psbc_web::listens_loading(app, ty) {
        return true;
    }
    dormant::listens(app, ty) || has_running_listener_for_active_server(app, ty)
}

/// Like [`wants_event_for_active_server`], evaluated against an arbitrary `server` without
/// checking out or swapping to that server's half.
#[cfg(not(target_arch = "wasm32"))]
pub fn wants_event_for_server(
    app: &App,
    server: &opencode_kit::servers::ServerKey,
    ty: &str,
) -> bool {
    dormant::listens(app, ty) || has_running_listener_for_server(app, server, ty)
}

/// Queues a server event for the plugins listening for its type, delivered on the next poll
/// with zero deep `serde_json::Value` clones via shared `Arc<Value>`.
pub fn server_event(app: &mut App, ty: &str, data: &std::sync::Arc<serde_json::Value>) {
    let dormant_hit = dormant::listens(app, ty);
    #[cfg(target_arch = "wasm32")]
    let loading_hit = runtime::psbc_web::listens_loading(app, ty);
    #[cfg(not(target_arch = "wasm32"))]
    let loading_hit = false;
    let (has_prefix_listener, deferred_goal) = {
        let plugins = rune::Tracked::untracked(&app.plugins);
        let has_prefix_listener = plugins
            .running()
            .any(|(_, p)| p.half.events.borrow().iter().any(|(_, prefix, _, _)| ty.starts_with(prefix.as_str())));
        let deferred_goal = ty == "rpc.opencode.goal.changed" && plugins.is_deferred("goal");
        (has_prefix_listener, deferred_goal)
    };
    if !dormant_hit && !loading_hit && !has_prefix_listener && !deferred_goal {
        return;
    }
    let srv = server_id_str(crate::servers::runtime::active(app)).to_owned();
    if dormant_hit {
        dormant::buffer_event(app, &srv, ty, data);
    } else if deferred_goal {
        dormant::buffer_deferred_event(app, "goal", &srv, ty, data);
    }
    #[cfg(target_arch = "wasm32")]
    if loading_hit {
        runtime::psbc_web::buffer_loading_event(app, &srv, ty, data);
    }
    if ty == "session.execution.succeeded" {
        dormant::prune_mismatched_badges(app);
    }
    dormant::on_server_event(app, &srv, ty, data);
    if !has_prefix_listener {
        return;
    }
    let active = crate::servers::runtime::active(app);
    let desired = crate::servers::runtime::desired(app);
    let is_window_srv = server_id_str(active) == server_id_str(&desired);
    let plugins = rune::Tracked::untracked(&app.plugins);
    let wanted = plugins.running().any(|(_, p)| {
        p.half.events.borrow().iter().any(|(_, prefix, server, _)| {
            ty.starts_with(prefix.as_str())
                && match server.as_deref() {
                    Some("*") => true,
                    Some(f) => f == srv,
                    None => is_window_srv,
                }
        })
    });
    if wanted {
        plugins.events.borrow_mut().push((srv, ty.to_owned(), std::sync::Arc::clone(data)));
        runtime::poll_state::mark_dirty(app);
    }
}

/// Fires `Composer.Submitted` non-blockingly on every running plugin listening to it.
pub fn composer_submitted(app: &App, session_id: Option<String>, directory: String, mode: &'static str) {
    app.later(Box::new(move |s: &mut App, tx: &mut Tx| {
        const SIGNAL: &str = "Composer.Submitted";
        runtime::boot::doze_owed(s);
        runtime::boot::adopt_later_signal(s, SIGNAL);
        dormant::wake_signal(s, SIGNAL);
        let payload = services::map([
            ("sessionId", session_id.map_or(Data::Nil, Data::String)),
            ("directory", if directory.is_empty() { Data::Nil } else { Data::String(directory) }),
            ("mode", Data::String(mode.to_owned())),
        ]);
        let count = s.plugins.list.len();
        let mut fired = false;
        for i in 0..count {
            let listens = s.plugins.list[i].running()
                && s.plugins.list[i]
                    .half
                    .adopted_vm
                    .get()
                    .is_some_and(|vm| s.plugins.list[i].half.has_signal(vm, SIGNAL));
            if listens {
                fired |= runtime::lifecycle::fire_named(s, i, SIGNAL, payload.clone());
            }
        }
        if fired {
            requests::carry_out(s, tx);
        }
    }));
}

/// Every plugin field gives up the keyboard (the side region switched tabs).
pub fn blur_fields(app: &mut App) {
    app.plugins.editors.get_mut().blur_all();
}

/// Whether a plugin's field has the keyboard.
pub fn field_focused(app: &App) -> bool {
    editors::any_focused(app)
}

/// A key a plugin's field hands over (`UiFieldProps.keys`): its editor's `KeyPressed` fires with
/// the key's name.
pub fn key_pressed(app: &mut App, plugin: &str, index: usize, key: &str, tx: &mut Tx) {
    if let Some(i) = app.plugins.find(plugin) {
        fire_named(app, i, &format!("editor.{index}.KeyPressed"), Data::String(key.to_owned()));
    }
    requests::carry_out(app, tx);
}

/// Enter in a plugin's field: its editor's `Submitted` fires with the text.
pub fn submitted(app: &mut App, plugin: &str, index: usize, tx: &mut Tx) {
    let text = editors::text_in(app, plugin, index);
    if let Some(i) = app.plugins.find(plugin) {
        fire_named(app, i, &format!("editor.{index}.Submitted"), Data::String(text));
    }
    requests::carry_out(app, tx);
}

/// Text changed in a plugin's bare field: fires `editor.{index}.Changed` synchronously so
/// address-bar inline completion and suggestion rows update in the same frame as the keystroke,
/// then syncs the editor & address-selection watch stamps against the post-handler state.
pub fn input_changed(app: &mut App, plugin: &str, index: usize, tx: &mut Tx) {
    let text = editors::text_in(app, plugin, index);
    if let Some(i) = app.plugins.find(plugin) {
        let name = format!("editor.{index}.Changed");
        fire_named(app, i, &name, Data::String(text));
        if let Some(eng) = runtime::engine::ready(app) { (eng.sync_editor_watches)(app, i, index); }
    }
    requests::carry_out(app, tx);
}

/// `--plugin-index`: each plugin, where it runs from, its state, and what it contributed.
pub fn print_index(app: &App) {
    for p in &app.plugins.list {
        eprintln!(
            "plugin index: plugin: {} {} (contract {}, {}, {}) from {}",
            p.manifest.id,
            p.manifest.version,
            p.manifest.contract,
            p.tier.label(),
            p.life.label(),
            p.origin.describe()
        );
        if let Some(e) = p.life.why() {
            eprintln!("plugin index: error: {}: {e}", p.manifest.id);
        }
        let c = p.half.contribs.borrow();
        for x in &c.panels {
            eprintln!(
                "plugin index: panel: {} {}{}",
                x.key,
                x.spec.title,
                if x.spec.launcher == Some(false) { ", no launcher" } else { "" }
            );
        }
        for x in &c.commands {
            eprintln!(
                "plugin index: command: {} {} [{}] section {:?}{}",
                x.key,
                x.spec.title,
                x.spec.bind.as_deref().unwrap_or_default(),
                x.spec.section,
                if x.spec.hidden == Some(true) { ", hidden" } else { "" }
            );
        }
        for x in &c.slots {
            eprintln!("plugin index: slot: {} {} (order {})", x.key, x.spec.at, x.spec.order.unwrap_or(0));
        }
        for x in &c.popovers {
            eprintln!("plugin index: popover: {}", x.key);
        }
        for x in &c.settings {
            eprintln!("plugin index: setting: {} {}", x.key, x.spec.title);
        }
    }
}

/// `--plugin-metrics`: as the window goes, each plugin's VM entries, renders, memo hits, rows,
/// time in the VM and heap, in all and since the first poll at or after `--plugin-metrics-from
/// <seconds>` (the idle window a proof measures).
impl Drop for PluginHost {
    fn drop(&mut self) {
        let mut withdrew = false;
        for p in &self.list {
            if let Some(vm) = p.script().and_then(machines::LiveVm::vm_id).or_else(|| p.half.adopted_vm.get()) {
                withdrew |= opencode_plugin_runtime::contracts::withdraw_vm(&p.half.id, plugin::Kind::Window, vm);
            }
        }
        if withdrew {
            let _ = EPOCH.try_with(|e| e.set(e.get().wrapping_add(1)));
        }
        dormant::close(self);
        if !crate::flag("--plugin-metrics") {
            return;
        }
        for p in &self.list {
            let Some(s) = p.script() else { continue };
            let m = s.metrics();
            let base = self.baseline.borrow().iter().find(|(id, _)| *id == p.manifest.id).map(|(_, b)| *b);
            let (calls, renders) = base.map_or((m.vm_calls, m.renders), |b| (m.vm_calls - b.0, m.renders - b.1));
            eprintln!(
                "plugin metrics: {} vm_calls {} renders {} rows {} vm_time_us {:.0} heap_kb {:.0} reloads {} | since mark: vm_calls {calls} renders {renders}",
                p.manifest.id,
                m.vm_calls,
                m.renders,
                m.rows,
                m.vm_time.as_secs_f64() * 1e6,
                s.memory() as f64 / 1024.0,
                m.reloads,
            );
        }
        let (hits, misses) = (self.hits.get(), self.renders.get());
        let mark = self.mark_hits.get();
        eprintln!(
            "plugin metrics: surfaces memo hits {hits} misses {misses} | since mark: hits {} misses {}",
            hits - mark.0,
            misses - mark.1
        );
    }
}

/// Notes the counters at the mark `--plugin-metrics-from` names, once.
pub(super) fn mark(host: &PluginHost, now: f64) {
    if !host.baseline.borrow().is_empty() || host.mark_hits.get() != (0, 0) {
        return;
    }
    let Some(from) = crate::arg("--plugin-metrics-from").and_then(|s| s.parse::<f64>().ok()) else { return };
    if now < from {
        return;
    }
    let base = host
        .list
        .iter()
        .filter_map(|p| Some((p.manifest.id.clone(), p.script().map(|s| (s.metrics().vm_calls, s.metrics().renders))?)))
        .collect();
    *host.baseline.borrow_mut() = base;
    host.mark_hits.set((host.hits.get(), host.renders.get()));
    eprintln!("plugin metrics: mark at {now:.2} s");
}

#[cfg(not(target_arch = "wasm32"))]
pub use feature::{browser_import_site, finish_app_quit, on_app_before_quit, on_host_window_closed};
pub use feature::{PluginHostFeature, workspace_removed};
