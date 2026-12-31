//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for the lazy
//! `settings_projects` WebAssembly chunk (`pages::projects`, `pages::project` General tab,
//! `pages::project::avatar`, `pages::project::menu`, and `pages::roles`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_core_ops`] and [`install_for`] synchronously before Frame 0
//! on unsplit web builds; on split builds it installs [`ProjectsCoreOps`] from `settings`
//! (`settings_projects_core_ops`) and calls [`install_for`] exclusively from its
//! `settings_projects` split loader.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::async_task::BoxFuture;
use opencode_kit::model::{Model, Project};
use opencode_kit::servers::ServerKey;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{Menu, PopupHost};
use opencode_ui::widgets::{BODY, button};
use rune::{El, FileHandle, Icon, Shadow, TextEdit, Tracked, Tx, col, el, row, text};
use rune_kit::ButtonVariant;
use serde_json::Value;

use crate::host::SettingsHost;
use crate::pages::roles::{Snapshot as AgentModelsSnapshot, SubagentEntry};
use crate::pages::{self, Page, header_with, models, page_with, projects, resolved_page, roles, servers};
use crate::search;

const TITLE_MODEL_TARGET: &str = "settings-title-model";
const MAX_STASHED_SERVERS: usize = 4;
const MAX_STASHED_CONFIG_BYTES: usize = 1 << 20;
const MAX_EDIT_GEN_SERVERS: usize = 16;
const MAX_EDIT_GEN_ROLES: usize = 128;

/// RAII token tracking an in-flight `GET /api/config` load and its pre-dispatch edit generation.
pub struct AgentModelsLoadGuard { start_gen: u64 }
impl AgentModelsLoadGuard {
    /// Global role-edit generation captured synchronously before the request was dispatched.
    #[inline] pub fn start_gen(&self) -> u64 { self.start_gen }
}
impl Drop for AgentModelsLoadGuard {
    fn drop(&mut self) {
        let remaining = IN_FLIGHT_AGENT_MODEL_LOADS.get().saturating_sub(1);
        IN_FLIGHT_AGENT_MODEL_LOADS.set(remaining);
        if remaining == 0 && CLEAR_EDIT_GENS_WHEN_IDLE.replace(false) { clear_role_edit_gens(); }
    }
}

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_projects` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

pub(crate) type MenuOpenCb = Box<dyn Fn(&mut dyn Any, &mut Tx)>;
pub(crate) type MenuPickCb = Box<dyn FnOnce(&mut dyn Any, Option<&str>, &mut Tx)>;
type FilterFieldFn = fn(&mut pages::State) -> &mut TextEdit;
type SelectPickFn = fn(&mut dyn SettingsHost, &str, &mut Tx);
type GhostPressFn = fn(&mut dyn SettingsHost, &mut Tx);
type GroupModelsFn = for<'a, 'b> fn(&'a [Model], &'b str) -> Vec<(String, Vec<&'a Model>)>;
type DotsMenuButtonFn = fn(&Pal, String, &'static str, f32, bool, MenuOpenCb) -> El;
type GhostButtonFn = fn(&Pal, &str, &str, Option<&'static Icon>, bool, bool, GhostPressFn) -> El;
type FilterFieldOpFn = fn(&Pal, &str, &str, &TextEdit, FilterFieldFn) -> El;
type CountFoldTriggerFn = fn(&Pal, &'static str, &'static str, usize, bool, GhostPressFn) -> El;
type SelectOpFn = fn(&dyn Any, &Pal, &str, &str, Vec<(String, String)>, &str, SelectPickFn) -> El;
type RowsOpFn = fn(&dyn SettingsHost, &Pal, f32, Vec<(&str, El)>) -> Vec<El>;
type ReadIconPatchHook = for<'a> fn(&'a str, &'static str, &'a FileHandle) -> BoxFuture<'a, Option<Value>>;
type ReloadHook = fn(&mut dyn Any);

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_projects` keeps no direct call edges into shared chrome helpers,
/// `models::group_models`, `roles::{current, select, subagents}`, `search::*`, `projects::{name, folder_name}`, or
/// `<H as SettingsHost>` / `<H as PopupHost>` vtables.
#[derive(Clone, Copy)]
pub struct ProjectsCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    servers_switcher: fn(&dyn Any, &Pal) -> Option<El>,
    projects_subtabs: fn(&Pal) -> El,
    roles_subtabs: fn(&dyn Any, &Pal) -> Option<El>,
    multi_server_name: fn(&dyn SettingsHost) -> Option<String>,
    menu_open: fn(&dyn Any, &str) -> bool,
    wire_menu_button: fn(El, String, MenuOpenCb) -> El,
    dots_menu_button: DotsMenuButtonFn,
    popup_open: fn(&mut dyn Any, Menu, String, &mut Tx, MenuPickCb),
    open_page: fn(&mut dyn SettingsHost, Page, &mut Tx),
    header_with: fn(&Pal, &str, &str, Option<El>) -> El,
    section: fn(&Pal, &str, Option<&str>, El) -> El,
    page_with: fn(&Pal, &str, El, El, bool) -> El,
    select: SelectOpFn,
    ghost_button: GhostButtonFn,
    filter_field: FilterFieldOpFn,
    tab_no_results: fn(&Pal, &str, &str) -> El,
    revealable: fn(&dyn SettingsHost, &Pal, &str, f32, El) -> El,
    rows: RowsOpFn,
    rows_wrap: fn() -> bool,
    list: fn(&Pal, &str, Vec<El>) -> El,
    setting: fn(&Pal, &str, &str, &str, El) -> El,
    setting_with: fn(&Pal, &str, &str, El, El, bool) -> El,
    about: fn(&Pal, &str) -> El,
    input_lift: fn(&Pal) -> [Shadow; 4],
    count_fold_trigger: CountFoldTriggerFn,
    folder_missing: fn(&Pal, &str) -> El,
    project_name: fn(&Project) -> String,
    folder_name: fn(&str) -> String,
    group_models: GroupModelsFn,
    roles_current: fn(&dyn SettingsHost, &str) -> String,
    roles_subagents: fn(&dyn SettingsHost) -> Vec<SubagentEntry>,
    roles_select: fn(&mut dyn SettingsHost, String, String),
    finish_install: fn(&mut dyn Any, &mut Tx, bool) -> bool,
}

#[derive(Clone, Copy)]
struct ProjectsHooks {
    project_general_view: fn(&dyn Any, &Pal, &Project) -> El,
    project_options: fn(&dyn Any, &Pal, &Project, &str, f32, bool) -> El,
    project_poll: fn(&mut dyn SettingsHost, &mut Tx) -> bool,
    project_flush_dirty: fn(&mut dyn SettingsHost, bool),
    project_resolve_project_id: fn(&mut dyn SettingsHost) -> bool,
    project_commit_rename: fn(&mut dyn SettingsHost, &mut Tx),
    read_icon_patch: ReadIconPatchHook,
    projects_view: fn(&dyn Any, &Pal) -> El,
    projects_poll: fn(&mut dyn SettingsHost) -> bool,
    roles_view: fn(&dyn Any, &Pal) -> El,
    title_model_section: fn(&dyn Any, &Pal) -> El,
    parse_agent_models: fn(&[u8]) -> Result<Option<AgentModelsSnapshot>, String>,
}

#[derive(Clone, Copy)]
struct FallbackKeys { card: &'static str, failed: &'static str, loading: &'static str, retry: &'static str, reload: &'static str }

#[derive(Clone, Copy)]
struct FallbackMeta<'a> { page_key: &'static str, keys: FallbackKeys, title: &'a str, description: &'a str, sectioned: bool }

#[derive(Clone, Copy, PartialEq, Eq)]
enum RevealScope { Projects, Roles, TitleModel }

/// One-shot capture for a Settings search or command-palette reveal while unloaded.
/// Mirrors `models::split_bridge::DeferredHighlight`: `saw_fading` distinguishes a brand-new `Lit`
/// reveal from the same reveal while preventing cancelled reveals from recapturing.
#[derive(Clone, Default)]
enum DeferredReveal { #[default] None, Pending { page: Page, target: String, stamp: u64, saw_fading: bool }, Cancelled { target: String, saw_fading: bool } }

enum StashedConfig { Bytes { bytes: Vec<u8>, start_gen: u64 }, Overflow }
type ServerEditGens = Vec<(ServerKey, u64, Vec<(String, u64)>)>;

thread_local! {
    static CORE_OPS: Cell<Option<ProjectsCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ProjectsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static HAS_STASHED_AGENT_MODELS: Cell<bool> = const { Cell::new(false) };
    static STASHED_AGENT_MODELS: RefCell<Vec<(ServerKey, StashedConfig)>> = const { RefCell::new(Vec::new()) };
    static ROLE_EDIT_SEQ: Cell<u64> = const { Cell::new(0) };
    static ROLE_EDIT_GENS: RefCell<ServerEditGens> = const { RefCell::new(Vec::new()) };
    static IN_FLIGHT_AGENT_MODEL_LOADS: Cell<usize> = const { Cell::new(0) };
    static CLEAR_EDIT_GENS_WHEN_IDLE: Cell<bool> = const { Cell::new(false) };
    static TRACK_ROLE_EDITS: Cell<bool> = const { Cell::new(false) };
    static PENDING_REVEAL: RefCell<DeferredReveal> = const { RefCell::new(DeferredReveal::None) };
}

#[inline] fn touch_ready() { MEMO_GEN.with(|c| c.set(c.get().wrapping_add(1))); READY_GEN.with(Tracked::touch); }
#[inline] fn subscribe_ready() { READY_GEN.with(|c| Tracked::token(c).record()); MEMO_GEN.with(rune::memo::track_generation); }
fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: ReloadHook) { HOST_WAKE.set(Some(wake)); HOST_RELOAD.set(Some(reload)); }

/// Updates the mirrored loader phase and invalidates subscribed Settings regions on change.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready) {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline] pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }
#[inline] pub fn has_stashed_agent_models() -> bool { HAS_STASHED_AGENT_MODELS.get() }
#[inline] pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get() || has_request() || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

/// Drops any stashed unparsed `/api/config` payload bytes without retaining memory across exits.
pub fn clear_stashed_agent_models() {
    HAS_STASHED_AGENT_MODELS.set(false);
    STASHED_AGENT_MODELS.with(|c| { let _dropped = c.take(); });
}

fn take_stashed_agent_models() -> Vec<(ServerKey, StashedConfig)> {
    HAS_STASHED_AGENT_MODELS.set(false);
    STASHED_AGENT_MODELS.with(RefCell::take)
}

fn cancel_pending_reveal() {
    PENDING_REVEAL.with(|c| {
        if let DeferredReveal::Pending { target, saw_fading, .. } = c.take() {
            *c.borrow_mut() = DeferredReveal::Cancelled { target, saw_fading };
        }
    });
}

/// Clears pending load state, stashed config bytes, and pending reveal capture when leaving
/// covered pages or closing Settings before settlement (preserves `Ready` and stale-build states).
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
    clear_stashed_agent_models();
    cancel_pending_reveal();
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false }) || ((cleared_load || cleared_retry) && cur == LoadState::Idle) {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
    }
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() { cancel_pending(); }

/// Captures the current monotonic role-edit generation before dispatching `GET /api/config`.
pub fn begin_agent_models_load() -> AgentModelsLoadGuard {
    CLEAR_EDIT_GENS_WHEN_IDLE.set(false);
    IN_FLIGHT_AGENT_MODEL_LOADS.set(IN_FLIGHT_AGENT_MODEL_LOADS.get().saturating_add(1));
    AgentModelsLoadGuard { start_gen: ROLE_EDIT_SEQ.get() }
}

/// Drops per-server role-edit generation entries immediately (window close or idle Settings close).
pub fn clear_role_edit_gens() {
    CLEAR_EDIT_GENS_WHEN_IDLE.set(false);
    ROLE_EDIT_GENS.with(|c| { let _dropped = c.take(); });
}

/// Clears per-server role-edit generations when Settings closes, or defers until in-flight `GET`s finish.
pub fn on_settings_closed_agent_models() {
    if IN_FLIGHT_AGENT_MODEL_LOADS.get() == 0 { clear_role_edit_gens(); } else { CLEAR_EDIT_GENS_WHEN_IDLE.set(true); }
}

/// Parses `GET /api/config` bytes immediately once loaded, or stashes the latest payload per
/// `server` (bounded to [`MAX_STASHED_SERVERS`] and [`MAX_STASHED_CONFIG_BYTES`]) with `start_gen`
/// so [`finish_install`] applies it synchronously without a second GET.
pub fn parse_or_stash_agent_models(server: &ServerKey, start_gen: u64, bytes: &[u8]) -> Result<Option<AgentModelsSnapshot>, String> {
    if let Some(hooks) = HOOKS.get() { return (hooks.parse_agent_models)(bytes); }
    let entry = if bytes.len() <= MAX_STASHED_CONFIG_BYTES { StashedConfig::Bytes { bytes: bytes.to_vec(), start_gen } } else { StashedConfig::Overflow };
    STASHED_AGENT_MODELS.with(|c| {
        let mut list = c.borrow_mut();
        list.retain(|(k, _)| k != server);
        if list.len() >= MAX_STASHED_SERVERS { let _evicted = list.remove(0); }
        list.push((server.clone(), entry));
    });
    HAS_STASHED_AGENT_MODELS.set(true);
    Ok(None)
}

/// Applies or merges a `GET /api/config` reply on the UI thread, preserving only roles on `key`
/// edited after `guard.start_gen()` while keeping all other overrides and custom subagents.
pub fn apply_agent_models_reply(s: &mut dyn SettingsHost, key: ServerKey, snapshot: Option<AgentModelsSnapshot>, guard: Option<AgentModelsLoadGuard>, tx: &mut Tx) {
    if !s.settings_open() && !is_ready() { clear_stashed_agent_models(); }
    if let Some(snapshot) = snapshot {
        let start_gen = guard.as_ref().map_or_else(|| ROLE_EDIT_SEQ.get(), AgentModelsLoadGuard::start_gen);
        tx.instant();
        apply_or_merge_agent_models(s, key, start_gen, snapshot);
    }
    drop(guard);
}

fn record_role_edit(server: &ServerKey, agent_id: String) {
    let seq = ROLE_EDIT_SEQ.get().wrapping_add(1);
    ROLE_EDIT_SEQ.set(seq);
    ROLE_EDIT_GENS.with(|c| {
        let mut entries = c.borrow_mut();
        let idx = if let Some(i) = entries.iter().position(|e| e.0 == *server) {
            entries[i].1 = seq; i
        } else if entries.len() >= MAX_EDIT_GEN_SERVERS && let Some(i) = entries.iter().enumerate().min_by_key(|(_, e)| e.1).map(|(i, _)| i) {
            entries[i] = (server.clone(), seq, Vec::new()); i
        } else { entries.push((server.clone(), seq, Vec::new())); entries.len() - 1 };
        let roles = &mut entries[idx].2;
        if let Some(entry) = roles.iter_mut().find(|e| e.0 == agent_id) { entry.1 = seq; return; }
        if roles.len() >= MAX_EDIT_GEN_ROLES && let Some(i) = roles.iter().enumerate().min_by_key(|(_, e)| e.1).map(|(i, _)| i) {
            roles[i] = (agent_id, seq); return;
        }
        roles.push((agent_id, seq));
    });
}

fn apply_or_merge_agent_models(s: &mut dyn SettingsHost, key: ServerKey, start_gen: u64, mut snapshot: AgentModelsSnapshot) {
    let newer: Vec<String> = ROLE_EDIT_GENS.with(|c| {
        let entries = c.borrow();
        match entries.iter().find(|e| e.0 == key) {
            Some((_, last_gen, roles)) if *last_gen > start_gen => roles.iter().filter(|e| e.1 > start_gen).map(|e| e.0.clone()).collect(),
            _ => Vec::new(),
        }
    });
    if !newer.is_empty() {
        let cur_models = s.settings_pages().roles.by_server.get(&key).map(|cur| &cur.models);
        for agent_id in newer {
            match cur_models.and_then(|m| m.get(&agent_id)) {
                Some(val) => { let _prev = snapshot.models.insert(agent_id, val.clone()); }
                None => { let _prev = snapshot.models.remove(&agent_id); }
            }
        }
    }
    let _prev = s.settings_pages_mut().roles.by_server.insert(key, snapshot);
}

/// Applies stashed `/api/config` bytes and replays any still-valid pending Settings search reveal
/// through `settings`-resident [`ProjectsCoreOps`] right after [`install_for`] completes.
#[inline] pub fn finish_install(host: &mut dyn Any, tx: &mut Tx, roles_visible: bool) -> bool {
    match CORE_OPS.get() { Some(core) => (core.finish_install)(host, tx, roles_visible), None => false }
}

/// Builds the `settings`-owned [`ProjectsCoreOps`] table for host `H`.
#[inline(never)] pub fn build_core_ops<H: SettingsHost + PopupHost + 'static>() -> ProjectsCoreOps { core_ops::build::<H>() }

/// Registers the `settings`-owned [`ProjectsCoreOps`] table (idempotent; first install wins).
#[inline] pub fn install_core_ops(ops: ProjectsCoreOps) { if CORE_OPS.get().is_none() { CORE_OPS.set(Some(ops)); } }

/// Returns `true` once [`install_core_ops`] has populated the `settings`-owned helper table.
#[inline] pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

#[inline] pub(crate) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> { (CORE_OPS.get()?.as_settings_host)(host) }
#[inline] fn as_settings_host_mut(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> { (CORE_OPS.get()?.as_settings_host_mut)(host) }
#[inline] pub(crate) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) { if let Some(h) = as_settings_host_mut(host) { f(h); } }
#[inline] pub(crate) fn with_settings_host_mut_or<R>(host: &mut dyn Any, default: R, f: impl FnOnce(&mut dyn SettingsHost) -> R) -> R { match as_settings_host_mut(host) { Some(h) => f(h), None => default } }
#[inline] pub(super) fn project_name_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> { Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.name) }
#[inline] pub(super) fn project_startup_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> { Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.startup) }
#[inline] pub(crate) fn project_rename_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> { Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.rename) }
#[inline] pub(crate) fn servers_switcher(host: &dyn Any, p: &Pal) -> Option<El> { (CORE_OPS.get()?.servers_switcher)(host, p) }
#[inline] pub(crate) fn projects_subtabs(p: &Pal) -> Option<El> { Some((CORE_OPS.get()?.projects_subtabs)(p)) }
#[inline] pub(crate) fn roles_subtabs(host: &dyn Any, p: &Pal) -> Option<El> { (CORE_OPS.get()?.roles_subtabs)(host, p) }
#[inline] pub(super) fn multi_server_name(s: &dyn SettingsHost) -> Option<String> { (CORE_OPS.get()?.multi_server_name)(s) }
#[inline] pub(crate) fn menu_open(host: &dyn Any, anchor: &str) -> bool { CORE_OPS.get().is_some_and(|c| (c.menu_open)(host, anchor)) }
#[inline] pub(crate) fn wire_menu_button(trigger: El, anchor: String, on_open: MenuOpenCb) -> El { match CORE_OPS.get() { Some(c) => (c.wire_menu_button)(trigger, anchor, on_open), None => trigger } }
#[inline] pub(super) fn dots_menu_button(p: &Pal, anchor: String, label: &'static str, size: f32, open: bool, on_open: MenuOpenCb) -> El { match CORE_OPS.get() { Some(c) => (c.dots_menu_button)(p, anchor, label, size, open, on_open), None => el() } }
#[inline] pub(crate) fn popup_open(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) { if let Some(c) = CORE_OPS.get() { (c.popup_open)(host, menu, anchor, tx, pick); } }
#[inline] pub(crate) fn open_page(s: &mut dyn SettingsHost, pg: Page, tx: &mut Tx) { if let Some(c) = CORE_OPS.get() { (c.open_page)(s, pg, tx); } }
#[inline] pub(crate) fn header_with_ops(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El { match CORE_OPS.get() { Some(c) => (c.header_with)(p, title, description, actions), None => el() } }
#[inline] pub(crate) fn section_ops(p: &Pal, key: &str, title: Option<&str>, content: El) -> El { match CORE_OPS.get() { Some(c) => (c.section)(p, key, title, content), None => el() } }
#[inline] pub(crate) fn page_with_ops(p: &Pal, key: &str, head: El, body: El, sectioned: bool) -> El { match CORE_OPS.get() { Some(c) => (c.page_with)(p, key, head, body, sectioned), None => el() } }
#[inline] pub(super) fn select(host: &dyn Any, p: &Pal, key: &str, label: &str, options: Vec<(String, String)>, current: &str, pick: SelectPickFn) -> El { match CORE_OPS.get() { Some(c) => (c.select)(host, p, key, label, options, current, pick), None => el() } }
#[inline] pub(crate) fn ghost_button(p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: GhostPressFn) -> El { match CORE_OPS.get() { Some(c) => (c.ghost_button)(p, key, label, glyph, muted, enabled, press), None => el() } }
#[inline] pub(crate) fn filter_field(p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: FilterFieldFn) -> El { match CORE_OPS.get() { Some(c) => (c.filter_field)(p, key, placeholder, edit, field), None => el() } }
#[inline] pub(crate) fn tab_no_results(p: &Pal, key: &str, query: &str) -> El { match CORE_OPS.get() { Some(c) => (c.tab_no_results)(p, key, query), None => el() } }
#[inline] pub(crate) fn revealable(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, row_el: El) -> El { match CORE_OPS.get() { Some(c) => (c.revealable)(s, p, target, inset, row_el), None => row_el } }
#[inline] pub(super) fn rows(s: &dyn SettingsHost, p: &Pal, inset: f32, items: Vec<(&str, El)>) -> Vec<El> { match CORE_OPS.get() { Some(c) => (c.rows)(s, p, inset, items), None => Vec::new() } }
#[inline] pub(crate) fn rows_wrap() -> bool { CORE_OPS.get().is_some_and(|c| (c.rows_wrap)()) }
#[inline] pub(crate) fn list(p: &Pal, key: &str, items: Vec<El>) -> El { match CORE_OPS.get() { Some(c) => (c.list)(p, key, items), None => el() } }
#[inline] pub(crate) fn setting(p: &Pal, key: &str, title: &str, description: &str, control: El) -> El { match CORE_OPS.get() { Some(c) => (c.setting)(p, key, title, description, control), None => el() } }
#[inline] pub(crate) fn setting_with(p: &Pal, key: &str, title: &str, about_el: El, control: El, centred: bool) -> El { match CORE_OPS.get() { Some(c) => (c.setting_with)(p, key, title, about_el, control, centred), None => el() } }
#[inline] pub(crate) fn about(p: &Pal, words: &str) -> El { match CORE_OPS.get() { Some(c) => (c.about)(p, words), None => el() } }
#[inline] pub(super) fn input_lift(p: &Pal) -> [Shadow; 4] { match CORE_OPS.get() { Some(c) => (c.input_lift)(p), None => [Shadow::default(); 4] } }
#[inline] pub(crate) fn count_fold_trigger(p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: GhostPressFn) -> El { match CORE_OPS.get() { Some(c) => (c.count_fold_trigger)(p, key, title, count, open, press), None => el() } }
#[inline] pub(super) fn folder_missing(p: &Pal, dir: &str) -> El { match CORE_OPS.get() { Some(c) => (c.folder_missing)(p, dir), None => el() } }
#[inline] pub(crate) fn project_name(x: &Project) -> String { match CORE_OPS.get() { Some(c) => (c.project_name)(x), None => String::new() } }
#[inline] pub(super) fn folder_name(dir: &str) -> String { match CORE_OPS.get() { Some(c) => (c.folder_name)(dir), None => String::new() } }
#[inline] pub(crate) fn group_models<'a>(models_list: &'a [Model], query: &str) -> Vec<(String, Vec<&'a Model>)> { match CORE_OPS.get() { Some(c) => (c.group_models)(models_list, query), None => Vec::new() } }
#[inline] pub(crate) fn roles_current(s: &dyn SettingsHost, agent_id: &str) -> String { match CORE_OPS.get() { Some(c) => (c.roles_current)(s, agent_id), None => String::new() } }
#[inline] pub(crate) fn roles_subagents(s: &dyn SettingsHost) -> Vec<SubagentEntry> { match CORE_OPS.get() { Some(c) => (c.roles_subagents)(s), None => Vec::new() } }
#[inline] pub(crate) fn roles_select(s: &mut dyn SettingsHost, agent_id: String, value: String) { if let Some(c) = CORE_OPS.get() { (c.roles_select)(s, agent_id, value); } }

/// Installs the live `ProjectsHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_projects` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

fn request_load() { if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) { wake_host(); } }

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { return; }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load { wake_host(); }
}

fn reveal_stamp_hash(s: &dyn SettingsHost, page: &Page, target: &str) -> u64 {
    let pages = s.settings_pages();
    let mut h = DefaultHasher::new();
    (page, target, &pages.server.key, &pages.find.query.text, pages.find.selected.as_deref()).hash(&mut h);
    h.finish()
}

fn target_matches_scope(s: &dyn SettingsHost, scope: RevealScope, target: &str) -> bool {
    match scope {
        RevealScope::Projects => target.starts_with("project-"),
        RevealScope::Roles => s.settings().model_roles() && (target == TITLE_MODEL_TARGET || target.starts_with("settings-subagent-model-")),
        RevealScope::TitleModel => !s.settings().model_roles() && target == TITLE_MODEL_TARGET,
    }
}

fn ensure_projects_target_mounted(s: &mut dyn SettingsHost, target: &str) -> bool {
    let Some(dir) = target.strip_prefix("project-") else { return false };
    let in_other = {
        let used = s.used_projects();
        let others = s.other_projects();
        let (found, in_other) = match used.iter().copied().find(|p| p.directory == dir) {
            Some(p) => (p, false),
            None => match others.iter().copied().find(|p| p.directory == dir) {
                Some(p) => (p, true),
                None => return false,
            },
        };
        if used.len() + others.len() > 7 || !others.is_empty() {
            let q = opencode_search::case_fold::lower_query(s.settings_pages().projects.filter.text.trim());
            if !q.is_empty() && !opencode_search::case_fold::contains_fold(&projects::name(found), &q) && !opencode_search::case_fold::contains_fold(&found.directory, &q) { return false; }
        }
        in_other
    };
    if in_other && !s.settings_pages().projects.others {
        s.settings_pages_mut().projects.others = true;
    }
    true
}

fn ensure_target_mounted(s: &mut dyn SettingsHost, page: &Page, target: &str) -> bool {
    match page {
        Page::Projects => ensure_projects_target_mounted(s, target),
        Page::Roles => {
            if !s.settings().model_roles() { return false; }
            if target == TITLE_MODEL_TARGET { return true; }
            let Some(agent_id) = target.strip_prefix("settings-subagent-model-") else { return false };
            let server = &s.settings_pages().server.key;
            s.settings_pages().roles.subagents(server).iter().any(|e| e.id == agent_id)
        }
        Page::Models => !s.settings().model_roles() && target == TITLE_MODEL_TARGET,
        _ => false,
    }
}

fn note_pending_reveal(s: &dyn SettingsHost, scope: RevealScope) {
    let Some(target) = search::revealed_target(s).filter(|t| target_matches_scope(s, scope, t)) else {
        PENDING_REVEAL.with(|c| { let _prev = c.take(); });
        return;
    };
    let page = resolved_page(s);
    let active = search::reveal_of(s, target);
    let target = target.to_owned();
    let stamp = reveal_stamp_hash(s, &page, &target);
    let models_cancelled = scope == RevealScope::TitleModel
        && active.is_some_and(models::split_bridge::is_title_model_highlight_cancelled);
    PENDING_REVEAL.with(|c| {
        let cur = c.take();
        if models_cancelled {
            let saw_fading = active == Some(false);
            *c.borrow_mut() = DeferredReveal::Cancelled { target, saw_fading };
            return;
        }
        let next = match (cur, active) {
            (DeferredReveal::None, Some(lit)) => DeferredReveal::Pending { page, target, stamp, saw_fading: !lit },
            (DeferredReveal::None | DeferredReveal::Cancelled { .. }, None) => DeferredReveal::None,
            (DeferredReveal::Pending { page: sp, target: st, saw_fading, .. }, Some(lit)) if st != target || sp != page || (saw_fading && lit) => DeferredReveal::Pending { page, target, stamp, saw_fading: !lit },
            (DeferredReveal::Pending { target: st, stamp: saved, saw_fading, .. }, Some(lit)) if stamp != saved => DeferredReveal::Cancelled { target: st, saw_fading: saw_fading || !lit },
            (DeferredReveal::Pending { page: sp, target: st, stamp: saved, saw_fading }, Some(lit)) => DeferredReveal::Pending { page: sp, target: st, stamp: saved, saw_fading: saw_fading || !lit },
            (DeferredReveal::Pending { page: sp, target: st, stamp: saved, saw_fading }, None) if st == target && sp == page && stamp == saved => DeferredReveal::Pending { page: sp, target: st, stamp: saved, saw_fading },
            (DeferredReveal::Pending { .. }, None) => DeferredReveal::None,
            (DeferredReveal::Cancelled { target: st, saw_fading }, Some(lit)) if st != target || (saw_fading && lit) => DeferredReveal::Pending { page, target, stamp, saw_fading: !lit },
            (DeferredReveal::Cancelled { target: st, saw_fading }, Some(lit)) => DeferredReveal::Cancelled { target: st, saw_fading: saw_fading || !lit },
        };
        *c.borrow_mut() = next;
    });
}

fn find_entry_for_reveal(s: &dyn SettingsHost, page: &Page, target: &str) -> Option<search::Entry> {
    let matches = |e: &search::Entry| e.page == *page && e.target.as_deref() == Some(target);
    if let Some(id) = s.settings_pages().find.selected.as_deref() && let Some(e) = search::find_by_id(s, id).filter(matches) { return Some(e); }
    let candidate = match page {
        Page::Projects => target.strip_prefix("project-").map(|dir| format!("project:{}:{dir}", s.settings_pages().server.key)),
        _ => Some(format!("{}:{target}", page.id())),
    };
    if let Some(id) = candidate && let Some(e) = search::find_by_id(s, &id).filter(matches) { return Some(e); }
    search::index(s).into_iter().find(matches)
}

fn replay_search_entry(s: &mut dyn SettingsHost, entry: &search::Entry, tx: &mut Tx) -> bool {
    let (focused, collapsed, from_rail, highlighted) = {
        let find = &s.settings_pages().find;
        (find.query.focused, find.collapsed_narrow, find.selected.as_deref() == Some(entry.id.as_str()), find.highlighted.clone())
    };
    if from_rail {
        search::open(s, entry, tx);
        let find = &mut s.settings_pages_mut().find;
        find.query.focused = focused;
        find.collapsed_narrow = collapsed;
        find.highlighted = highlighted;
        return true;
    }
    if focused { return false; }
    search::reveal(s, entry, tx);
    true
}

fn replay_pending_reveal(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let replayed_own = match PENDING_REVEAL.with(RefCell::take) {
        DeferredReveal::Pending { page, target, stamp, .. } => {
            let valid = s.settings_open()
                && resolved_page(s) == page
                && !(page == Page::Models && s.settings().model_roles())
                && reveal_stamp_hash(s, &page, &target) == stamp
                && search::revealed_target(s) == Some(target.as_str());
            if valid && let Some(entry) = find_entry_for_reveal(s, &page, &target) {
                let can_replay = {
                    let find = &s.settings_pages().find;
                    find.selected.as_deref() == Some(entry.id.as_str()) || !find.query.focused
                };
                if target == TITLE_MODEL_TARGET && page == Page::Models {
                    models::split_bridge::clear_pending_title_model_highlight();
                }
                can_replay && ensure_target_mounted(s, &page, &target) && replay_search_entry(s, &entry, tx)
            } else {
                false
            }
        }
        DeferredReveal::None | DeferredReveal::Cancelled { .. } => false,
    };
    replayed_own || (models::split_bridge::is_ready() && models::split_bridge::replay_pending_title_model_highlight(s, tx))
}

fn apply_stashed_agent_models(s: &mut dyn SettingsHost, roles_visible: bool) -> bool {
    let items = take_stashed_agent_models();
    if items.is_empty() { return false; }
    let parse = HOOKS.get().map(|h| h.parse_agent_models);
    let current = s.settings_pages().server.key.clone();
    let mut changed = false;
    let mut overflow_current = false;
    for (key, item) in items {
        match item {
            StashedConfig::Bytes { bytes, start_gen } => {
                if let Some(parse) = parse && let Ok(Some(snapshot)) = parse(&bytes) {
                    apply_or_merge_agent_models(s, key, start_gen, snapshot);
                    changed = true;
                }
            }
            StashedConfig::Overflow => overflow_current |= roles_visible && key == current,
        }
    }
    if overflow_current { roles::load(s); }
    changed
}

fn note_deferred(s: &dyn SettingsHost, scope: Option<RevealScope>) -> LoadState {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    let state = LOAD_STATE.get();
    if matches!(state, LoadState::Idle | LoadState::Loading) {
        match scope {
            Some(scope) => note_pending_reveal(s, scope),
            None => PENDING_REVEAL.with(|c| { let _prev = c.take(); }),
        }
    }
    state
}

// `search/mod.rs` indexes projects under `Page::Projects` and currently emits no entries for
// `Page::Project(_, Tab::General)`, so pass `None` to clear any stale reveal without capturing.
pub(super) fn project_general_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    if let Some(hooks) = HOOKS.get() { return (hooks.project_general_view)(s, p, x); }
    let state = note_deferred(s, None);
    let title = projects::name(x);
    let keys = FallbackKeys { card: "settings-project-list", failed: "settings-project-split-failed", loading: "settings-project-split-loading", retry: "settings-project-split-retry", reload: "settings-project-split-reload" };
    fallback_page::<H>(p, FallbackMeta { page_key: "settings-project-page", keys, title: &title, description: "", sectioned: false }, None, state)
}

pub(crate) fn projects_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() { return (hooks.projects_view)(s, p); }
    let state = note_deferred(s, Some(RevealScope::Projects));
    let keys = FallbackKeys { card: "settings-projects", failed: "settings-projects-split-failed", loading: "settings-projects-split-loading", retry: "settings-projects-split-retry", reload: "settings-projects-split-reload" };
    fallback_page::<H>(p, FallbackMeta { page_key: "settings-projects-page", keys, title: t!("settings.projects.title"), description: t!("settings.projects.description"), sectioned: false }, servers::switcher(s, p), state)
}

pub(crate) fn roles_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() { return (hooks.roles_view)(s, p); }
    let state = note_deferred(s, Some(RevealScope::Roles));
    let keys = FallbackKeys { card: "settings-roles", failed: "settings-roles-split-failed", loading: "settings-roles-split-loading", retry: "settings-roles-split-retry", reload: "settings-roles-split-reload" };
    fallback_page::<H>(p, FallbackMeta { page_key: "settings-roles-page", keys, title: t!("settings.roles.title"), description: t!("settings.roles.description"), sectioned: true }, servers::switcher(s, p), state)
}

pub(crate) fn title_model_section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() { return (hooks.title_model_section)(s, p); }
    let state = note_deferred(s, Some(RevealScope::TitleModel));
    let keys = FallbackKeys { card: "settings-models-title-model-list", failed: "settings-title-model-split-failed", loading: "settings-title-model-split-loading", retry: "settings-title-model-split-retry", reload: "settings-title-model-split-reload" };
    col().key("settings-models-preferences").w_full().mb(12.0).child(fallback_card::<H>(p, keys, state))
}

pub(super) fn options_with<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project, key: &str, size: f32, row_menu: bool) -> El {
    match HOOKS.get() { Some(h) => (h.project_options)(s, p, x, key, size, row_menu), None => el() }
}
pub(super) fn project_poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool { HOOKS.get().is_some_and(|h| (h.project_poll)(s, tx)) }
pub(super) fn project_flush_dirty(s: &mut dyn SettingsHost, force: bool) { if let Some(h) = HOOKS.get() { (h.project_flush_dirty)(s, force); } }
pub(super) fn project_resolve_project_id(s: &mut dyn SettingsHost) -> bool { HOOKS.get().is_some_and(|h| (h.project_resolve_project_id)(s)) }
pub(super) fn project_commit_rename(s: &mut dyn SettingsHost, tx: &mut Tx) { if let Some(h) = HOOKS.get() { (h.project_commit_rename)(s, tx); } }
pub(super) async fn read_icon_patch(color: &str, mime: &'static str, handle: &FileHandle) -> Option<Value> {
    match HOOKS.get().map(|h| (h.read_icon_patch)(color, mime, handle)) { Some(fut) => fut.await, None => None }
}
pub(crate) fn projects_poll(s: &mut dyn SettingsHost) -> bool { HOOKS.get().is_some_and(|h| (h.projects_poll)(s)) }
pub(crate) fn parse_global_agent_models_bytes(bytes: &[u8]) -> Result<Option<AgentModelsSnapshot>, String> {
    match HOOKS.get() { Some(h) => (h.parse_agent_models)(bytes), None => Ok(None) }
}

fn fallback_card<H: SettingsHost + 'static>(p: &Pal, keys: FallbackKeys, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale { (t!("rune.plugins.reload"), keys.reload) } else { (t!("common.retry"), keys.retry) };
            let action = button(action_label, ButtonVariant::Neutral)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale { if let Some(reload) = HOST_RELOAD.get() { reload(s); } return; }
                    request_retry();
                    touch_ready();
                })
                .build(k)
                .key(action_key);
            row().key(keys.failed).w_full().gap(12.0).center_y()
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap().grow(1.0).shrink().min_w(0.0))
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => row()
            .key(keys.loading).role("status").w_full().gap(8.0).center_y()
            .child(opencode_ui::widgets::loader().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    col().key(keys.card).w_full().padding(pad).radius(8.0).fill(p.layer1).box_shadow(Pal::ring_in(p.border)).child(content)
}

fn fallback_page<H: SettingsHost + 'static>(p: &Pal, meta: FallbackMeta<'_>, switcher: Option<El>, state: LoadState) -> El {
    page_with(p, meta.page_key, header_with(p, meta.title, meta.description, switcher), fallback_card::<H>(p, meta.keys, state), meta.sectioned)
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;
    use std::cell::RefCell;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{self, Menu, MenuButton as _, PopupHost};
    use rune::{El, Icon, Tx, el};

    use super::{
        GhostPressFn, MenuOpenCb, MenuPickCb, PENDING_REVEAL, ProjectsCoreOps, SelectPickFn,
        SubagentEntry, TRACK_ROLE_EDITS, apply_stashed_agent_models, clear_stashed_agent_models, record_role_edit, replay_pending_reveal,
    };
    use crate::host::SettingsHost;
    use crate::pages::{self, models, project, projects, roles, servers};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> { match host.downcast_ref::<H>() { Some(s) => Some(s), None => None } }
    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> { match host.downcast_mut::<H>() { Some(s) => Some(s), None => None } }
    fn servers_switcher<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> { host.downcast_ref::<H>().and_then(|s| servers::switcher(s, p)) }
    fn projects_subtabs<H: SettingsHost + 'static>(p: &Pal) -> El { pages::subtabs::projects::<H>(p, &pages::Page::Projects) }
    fn roles_subtabs<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> { host.downcast_ref::<H>().and_then(|s| pages::subtabs::models::<H>(s, p, &pages::Page::Roles)) }
    fn multi_server_name(s: &dyn SettingsHost) -> Option<String> { (servers::inventory::list(s).len() > 1).then(|| servers::inventory::selected(s).name) }
    fn menu_open<H: PopupHost + 'static>(host: &dyn Any, anchor: &str) -> bool { host.downcast_ref::<H>().is_some_and(|s| <H as PopupHost>::popup(s).open_at(anchor)) }
    fn wire_menu_button<H: PopupHost + 'static>(trigger: El, anchor: String, on_open: MenuOpenCb) -> El { trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| on_open(s, tx)) }
    fn dots_menu_button<H: PopupHost + 'static>(p: &Pal, anchor: String, label: &'static str, size: f32, open: bool, on_open: MenuOpenCb) -> El {
        popup::dots_menu_button::<H>(p, anchor, label, size, open, move |s: &mut H, tx: &mut Tx| on_open(s, tx))
    }
    fn popup_open<H: PopupHost + 'static>(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
        if let Some(s) = host.downcast_mut::<H>() { popup::open(s, menu, anchor, tx, move |s: &mut H, picked: Option<&str>, tx: &mut Tx| pick(s, picked, tx)); }
    }
    fn select<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal, key: &str, label: &str, options: Vec<(String, String)>, current: &str, pick: SelectPickFn) -> El {
        host.downcast_ref::<H>().map_or_else(el, |s| pages::select(s, p, key, label, options, current, pick))
    }
    fn ghost_button<H: SettingsHost + 'static>(p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: GhostPressFn) -> El {
        pages::ghost_button::<H>(p, key, label, glyph, muted, enabled, press)
    }
    fn roles_current(s: &dyn SettingsHost, agent_id: &str) -> String { let p = s.settings_pages(); p.roles.current(&p.server.key, agent_id).to_owned() }
    fn roles_subagents(s: &dyn SettingsHost) -> Vec<SubagentEntry> { let p = s.settings_pages(); p.roles.subagents(&p.server.key) }
    fn roles_select(s: &mut dyn SettingsHost, agent_id: String, value: String) {
        if !TRACK_ROLE_EDITS.get() { roles::select(s, agent_id, value); return; }
        let key = s.settings_pages().server.key.clone();
        let edit_id = (s.settings_pages().roles.current(&key, &agent_id) != value).then(|| agent_id.clone());
        roles::select(s, agent_id, value);
        if let Some(id) = edit_id { record_role_edit(&key, id); }
    }
    fn finish_install<H: SettingsHost + 'static>(host: &mut dyn Any, tx: &mut Tx, roles_visible: bool) -> bool {
        let Some(s) = host.downcast_mut::<H>() else {
            clear_stashed_agent_models();
            PENDING_REVEAL.with(|c| { let _prev = RefCell::take(c); });
            return false;
        };
        TRACK_ROLE_EDITS.set(true);
        apply_stashed_agent_models(s, roles_visible) | replay_pending_reveal(s, tx)
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ProjectsCoreOps {
        ProjectsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            servers_switcher: servers_switcher::<H>,
            projects_subtabs: projects_subtabs::<H>,
            roles_subtabs: roles_subtabs::<H>,
            multi_server_name,
            menu_open: menu_open::<H>,
            wire_menu_button: wire_menu_button::<H>,
            dots_menu_button: dots_menu_button::<H>,
            popup_open: popup_open::<H>,
            open_page: pages::open_page,
            header_with: pages::header_with,
            section: pages::section,
            page_with: pages::page_with,
            select: select::<H>,
            ghost_button: ghost_button::<H>,
            filter_field: pages::filter_field::<H>,
            tab_no_results: pages::tab_no_results,
            revealable: pages::revealable,
            rows: pages::rows,
            rows_wrap: crate::rows_wrap,
            list: crate::list,
            setting: crate::setting,
            setting_with: crate::setting_with,
            about: crate::about,
            input_lift: crate::input_lift,
            count_fold_trigger: crate::count_fold_trigger::<H>,
            folder_missing: project::folder_missing,
            project_name: projects::name,
            folder_name: projects::folder_name,
            group_models: models::group_models,
            roles_current,
            roles_subagents,
            roles_select,
            finish_install: finish_install::<H>,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use opencode_kit::async_task::BoxFuture;
    use rune::FileHandle;
    use serde_json::Value;

    use super::ProjectsHooks;
    use crate::pages::project::{self, avatar, menu};
    use crate::pages::{projects, roles};

    fn read_icon_patch_hook<'a>(color: &'a str, mime: &'static str, handle: &'a FileHandle) -> BoxFuture<'a, Option<Value>> {
        Box::pin(avatar::read_icon_patch_impl(color, mime, handle))
    }

    pub(super) fn build<H: 'static>() -> ProjectsHooks {
        ProjectsHooks {
            project_general_view: project::general_any::<H>,
            project_options: menu::options_with_any,
            project_poll: project::poll_impl,
            project_flush_dirty: project::flush_dirty_impl,
            project_resolve_project_id: project::resolve_project_id_impl,
            project_commit_rename: project::commit_project_rename_impl,
            read_icon_patch: read_icon_patch_hook,
            projects_view: projects::view_any::<H>,
            projects_poll: projects::poll_impl,
            roles_view: roles::view_any::<H>,
            title_model_section: roles::title_model_section_any::<H>,
            parse_agent_models: roles::parse_global_agent_models_bytes_impl,
        }
    }
}
