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
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::async_task::BoxFuture;
use opencode_kit::model::{Model, Project};
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{Menu, PopupHost};
use opencode_ui::widgets::{BODY, button};
use rune::{El, FileHandle, Icon, Shadow, TextEdit, Tracked, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, Loader};
use serde_json::Value;

use crate::host::SettingsHost;
use crate::pages::roles::Snapshot as AgentModelsSnapshot;
use crate::pages::{self, Page, header_with, page_with, projects, servers};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_projects` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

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
/// `models::group_models`, `roles::{load, select}`, `projects::{name, folder_name}`, or
/// `<H as SettingsHost>` / `<H as PopupHost>` vtables.
#[derive(Clone, Copy)]
pub struct ProjectsCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    servers_switcher: fn(&dyn Any, &Pal) -> Option<El>,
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
    roles_load: fn(&mut dyn SettingsHost),
    roles_select: fn(&mut dyn SettingsHost, String, String),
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
struct FallbackKeys {
    card: &'static str,
    failed: &'static str,
    loading: &'static str,
    retry: &'static str,
    reload: &'static str,
}

#[derive(Clone, Copy)]
struct FallbackMeta<'a> {
    page_key: &'static str,
    keys: FallbackKeys,
    title: &'a str,
    description: &'a str,
    sectioned: bool,
}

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
    static MISSED_AGENT_MODELS_PARSE: Cell<bool> = const { Cell::new(false) };
}

#[inline]
fn touch_ready() {
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

#[inline]
fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() {
        wake();
    }
}

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: ReloadHook) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

/// Updates the mirrored loader phase and invalidates subscribed Settings regions on change.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next
        || cur == LoadState::Ready
        || (matches!(cur, LoadState::Failed { stale: true }) && next != LoadState::Ready)
    {
        return;
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline]
pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline]
pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline]
pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline]
pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }
#[inline]
pub fn take_missed_agent_models_parse() -> bool { MISSED_AGENT_MODELS_PARSE.replace(false) }
#[inline]
pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get()
        || has_request()
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

/// Clears pending load state when leaving covered pages or closing Settings before settlement.
/// Preserves terminal `Ready` and stale-build states.
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
    MISSED_AGENT_MODELS_PARSE.set(false);
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
        || ((cleared_load || cleared_retry) && cur == LoadState::Idle)
    {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
    }
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() { cancel_pending(); }

/// Re-issues `roles::load` through `settings`-resident [`ProjectsCoreOps`] when a `GET /api/config`
/// reply completed before `settings_projects` finished installing.
pub fn reload_roles(host: &mut dyn Any) {
    if let Some(core) = CORE_OPS.get()
        && let Some(h) = (core.as_settings_host_mut)(host)
    {
        (core.roles_load)(h);
    }
}

/// Builds the `settings`-owned [`ProjectsCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + PopupHost + 'static>() -> ProjectsCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`ProjectsCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: ProjectsCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Returns `true` once [`install_core_ops`] has populated the `settings`-owned helper table.
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

#[inline]
pub(crate) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host)(host), None => None }
}
#[inline]
fn as_settings_host_mut(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host_mut)(host), None => None }
}
#[inline]
pub(crate) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) {
    if let Some(h) = as_settings_host_mut(host) { f(h); }
}
#[inline]
pub(crate) fn with_settings_host_mut_or<R>(host: &mut dyn Any, default: R, f: impl FnOnce(&mut dyn SettingsHost) -> R) -> R {
    match as_settings_host_mut(host) { Some(h) => f(h), None => default }
}
#[inline]
pub(super) fn project_name_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> {
    Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.name)
}
#[inline]
pub(super) fn project_startup_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> {
    Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.startup)
}
#[inline]
pub(crate) fn project_rename_field_mut(host: &mut dyn Any) -> Option<&mut TextEdit> {
    Some(&mut as_settings_host_mut(host)?.settings_pages_mut().project.rename)
}
#[inline]
pub(crate) fn servers_switcher(host: &dyn Any, p: &Pal) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.servers_switcher)(host, p), None => None }
}
#[inline]
pub(super) fn multi_server_name(s: &dyn SettingsHost) -> Option<String> {
    match CORE_OPS.get() { Some(core) => (core.multi_server_name)(s), None => None }
}
#[inline]
pub(crate) fn menu_open(host: &dyn Any, anchor: &str) -> bool {
    match CORE_OPS.get() { Some(core) => (core.menu_open)(host, anchor), None => false }
}
#[inline]
pub(crate) fn wire_menu_button(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
    match CORE_OPS.get() { Some(core) => (core.wire_menu_button)(trigger, anchor, on_open), None => trigger }
}
#[inline]
pub(super) fn dots_menu_button(p: &Pal, anchor: String, label: &'static str, size: f32, open: bool, on_open: MenuOpenCb) -> El {
    match CORE_OPS.get() { Some(core) => (core.dots_menu_button)(p, anchor, label, size, open, on_open), None => el() }
}
#[inline]
pub(crate) fn popup_open(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
    if let Some(core) = CORE_OPS.get() { (core.popup_open)(host, menu, anchor, tx, pick); }
}
#[inline]
pub(crate) fn open_page(s: &mut dyn SettingsHost, pg: Page, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() { (core.open_page)(s, pg, tx); }
}
#[inline]
pub(crate) fn header_with_ops(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El {
    match CORE_OPS.get() { Some(core) => (core.header_with)(p, title, description, actions), None => el() }
}
#[inline]
pub(crate) fn section_ops(p: &Pal, key: &str, title: Option<&str>, content: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.section)(p, key, title, content), None => el() }
}
#[inline]
pub(crate) fn page_with_ops(p: &Pal, key: &str, head: El, body: El, sectioned: bool) -> El {
    match CORE_OPS.get() { Some(core) => (core.page_with)(p, key, head, body, sectioned), None => el() }
}
#[inline]
pub(super) fn select(host: &dyn Any, p: &Pal, key: &str, label: &str, options: Vec<(String, String)>, current: &str, pick: SelectPickFn) -> El {
    match CORE_OPS.get() { Some(core) => (core.select)(host, p, key, label, options, current, pick), None => el() }
}
#[inline]
pub(crate) fn ghost_button(p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: GhostPressFn) -> El {
    match CORE_OPS.get() { Some(core) => (core.ghost_button)(p, key, label, glyph, muted, enabled, press), None => el() }
}
#[inline]
pub(crate) fn filter_field(p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: FilterFieldFn) -> El {
    match CORE_OPS.get() { Some(core) => (core.filter_field)(p, key, placeholder, edit, field), None => el() }
}
#[inline]
pub(crate) fn tab_no_results(p: &Pal, key: &str, query: &str) -> El {
    match CORE_OPS.get() { Some(core) => (core.tab_no_results)(p, key, query), None => el() }
}
#[inline]
pub(crate) fn revealable(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, row_el: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.revealable)(s, p, target, inset, row_el), None => row_el }
}
#[inline]
pub(super) fn rows(s: &dyn SettingsHost, p: &Pal, inset: f32, items: Vec<(&str, El)>) -> Vec<El> {
    match CORE_OPS.get() { Some(core) => (core.rows)(s, p, inset, items), None => Vec::new() }
}
#[inline]
pub(crate) fn rows_wrap() -> bool {
    match CORE_OPS.get() { Some(core) => (core.rows_wrap)(), None => false }
}
#[inline]
pub(crate) fn list(p: &Pal, key: &str, items: Vec<El>) -> El {
    match CORE_OPS.get() { Some(core) => (core.list)(p, key, items), None => el() }
}
#[inline]
pub(crate) fn setting(p: &Pal, key: &str, title: &str, description: &str, control: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.setting)(p, key, title, description, control), None => el() }
}
#[inline]
pub(crate) fn setting_with(p: &Pal, key: &str, title: &str, about_el: El, control: El, centred: bool) -> El {
    match CORE_OPS.get() { Some(core) => (core.setting_with)(p, key, title, about_el, control, centred), None => el() }
}
#[inline]
pub(crate) fn about(p: &Pal, words: &str) -> El {
    match CORE_OPS.get() { Some(core) => (core.about)(p, words), None => el() }
}
#[inline]
pub(super) fn input_lift(p: &Pal) -> [Shadow; 4] {
    match CORE_OPS.get() { Some(core) => (core.input_lift)(p), None => [Shadow::default(); 4] }
}
#[inline]
pub(crate) fn count_fold_trigger(p: &Pal, key: &'static str, title: &'static str, count: usize, open: bool, press: GhostPressFn) -> El {
    match CORE_OPS.get() { Some(core) => (core.count_fold_trigger)(p, key, title, count, open, press), None => el() }
}
#[inline]
pub(super) fn folder_missing(p: &Pal, dir: &str) -> El {
    match CORE_OPS.get() { Some(core) => (core.folder_missing)(p, dir), None => el() }
}
#[inline]
pub(crate) fn project_name(x: &Project) -> String {
    match CORE_OPS.get() { Some(core) => (core.project_name)(x), None => String::new() }
}
#[inline]
pub(super) fn folder_name(dir: &str) -> String {
    match CORE_OPS.get() { Some(core) => (core.folder_name)(dir), None => String::new() }
}
#[inline]
pub(crate) fn group_models<'a>(models: &'a [Model], query: &str) -> Vec<(String, Vec<&'a Model>)> {
    match CORE_OPS.get() { Some(core) => (core.group_models)(models, query), None => Vec::new() }
}
#[inline]
pub(crate) fn roles_select(s: &mut dyn SettingsHost, agent_id: String, value: String) {
    if let Some(core) = CORE_OPS.get() { (core.roles_select)(s, agent_id, value); }
}

/// Installs the live `ProjectsHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_projects` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
}

fn request_load() {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        wake_host();
    }
}

fn request_retry() {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) {
        return;
    }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    if !prev_retry || !prev_load {
        wake_host();
    }
}

fn note_deferred() -> LoadState {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    LOAD_STATE.get()
}

pub(super) fn project_general_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, x: &Project) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.project_general_view)(s, p, x);
    }
    let state = note_deferred();
    let title = projects::name(x);
    fallback_page::<H>(
        p,
        FallbackMeta {
            page_key: "settings-project-page",
            keys: FallbackKeys {
                card: "settings-project-list",
                failed: "settings-project-split-failed",
                loading: "settings-project-split-loading",
                retry: "settings-project-split-retry",
                reload: "settings-project-split-reload",
            },
            title: &title,
            description: "",
            sectioned: false,
        },
        None,
        state,
    )
}

pub(crate) fn projects_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.projects_view)(s, p);
    }
    let state = note_deferred();
    fallback_page::<H>(
        p,
        FallbackMeta {
            page_key: "settings-projects-page",
            keys: FallbackKeys {
                card: "settings-projects",
                failed: "settings-projects-split-failed",
                loading: "settings-projects-split-loading",
                retry: "settings-projects-split-retry",
                reload: "settings-projects-split-reload",
            },
            title: t!("settings.projects.title"),
            description: t!("settings.projects.description"),
            sectioned: false,
        },
        servers::switcher(s, p),
        state,
    )
}

pub(crate) fn roles_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.roles_view)(s, p);
    }
    let state = note_deferred();
    fallback_page::<H>(
        p,
        FallbackMeta {
            page_key: "settings-roles-page",
            keys: FallbackKeys {
                card: "settings-roles",
                failed: "settings-roles-split-failed",
                loading: "settings-roles-split-loading",
                retry: "settings-roles-split-retry",
                reload: "settings-roles-split-reload",
            },
            title: t!("settings.roles.title"),
            description: t!("settings.roles.description"),
            sectioned: true,
        },
        servers::switcher(s, p),
        state,
    )
}

pub(crate) fn title_model_section<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.title_model_section)(s, p);
    }
    let state = note_deferred();
    col()
        .key("settings-models-preferences")
        .w_full()
        .mb(12.0)
        .child(fallback_card::<H>(
            p,
            FallbackKeys {
                card: "settings-models-title-model-list",
                failed: "settings-title-model-split-failed",
                loading: "settings-title-model-split-loading",
                retry: "settings-title-model-split-retry",
                reload: "settings-title-model-split-reload",
            },
            state,
        ))
}

pub(super) fn options_with<H: SettingsHost + PopupHost + 'static>(
    s: &H, p: &Pal, x: &Project, key: &str, size: f32, row_menu: bool,
) -> El {
    match HOOKS.get() {
        Some(hooks) => (hooks.project_options)(s, p, x, key, size, row_menu),
        None => el(),
    }
}

pub(super) fn project_poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    match HOOKS.get() { Some(hooks) => (hooks.project_poll)(s, tx), None => false }
}

pub(super) fn project_flush_dirty(s: &mut dyn SettingsHost, force: bool) {
    if let Some(hooks) = HOOKS.get() { (hooks.project_flush_dirty)(s, force); }
}

pub(super) fn project_resolve_project_id(s: &mut dyn SettingsHost) -> bool {
    match HOOKS.get() { Some(hooks) => (hooks.project_resolve_project_id)(s), None => false }
}

pub(super) fn project_commit_rename(s: &mut dyn SettingsHost, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() { (hooks.project_commit_rename)(s, tx); }
}

pub(super) async fn read_icon_patch(color: &str, mime: &'static str, handle: &FileHandle) -> Option<Value> {
    let fut = HOOKS.get().map(|hooks| (hooks.read_icon_patch)(color, mime, handle));
    match fut {
        Some(fut) => fut.await,
        None => None,
    }
}

pub(crate) fn projects_poll(s: &mut dyn SettingsHost) -> bool {
    match HOOKS.get() { Some(hooks) => (hooks.projects_poll)(s), None => false }
}

pub(crate) fn parse_global_agent_models_bytes(bytes: &[u8]) -> Result<Option<AgentModelsSnapshot>, String> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.parse_agent_models)(bytes);
    }
    MISSED_AGENT_MODELS_PARSE.set(true);
    Ok(None)
}

fn fallback_card<H: SettingsHost + 'static>(p: &Pal, keys: FallbackKeys, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), keys.reload)
            } else {
                (t!("common.retry"), keys.retry)
            };
            let action = button(action_label, ButtonVariant::Neutral)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale {
                        if let Some(reload) = HOST_RELOAD.get() {
                            reload(s);
                        }
                        return;
                    }
                    request_retry();
                    touch_ready();
                })
                .build(k)
                .key(action_key);
            row()
                .key(keys.failed)
                .w_full()
                .gap(12.0)
                .center_y()
                .child(
                    text(t!("common.requestFailed"))
                        .role("alert")
                        .font(BODY)
                        .color(p.muted)
                        .wrap()
                        .grow(1.0)
                        .shrink()
                        .min_w(0.0),
                )
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => row()
            .key(keys.loading)
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    col()
        .key(keys.card)
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content)
}

fn fallback_page<H: SettingsHost + 'static>(
    p: &Pal, meta: FallbackMeta<'_>, switcher: Option<El>, state: LoadState,
) -> El {
    page_with(
        p,
        meta.page_key,
        header_with(p, meta.title, meta.description, switcher),
        fallback_card::<H>(p, meta.keys, state),
        meta.sectioned,
    )
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{self, Menu, MenuButton as _, PopupHost};
    use rune::{El, Icon, Tx, el};

    use super::{GhostPressFn, MenuOpenCb, MenuPickCb, ProjectsCoreOps, SelectPickFn};
    use crate::host::SettingsHost;
    use crate::pages::{self, models, project, projects, roles, servers};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() { Some(s) => Some(s), None => None }
    }
    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() { Some(s) => Some(s), None => None }
    }
    fn servers_switcher<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => servers::switcher(s, p), None => None }
    }
    fn multi_server_name(s: &dyn SettingsHost) -> Option<String> {
        (servers::inventory::list(s).len() > 1).then(|| servers::inventory::selected(s).name)
    }
    fn menu_open<H: PopupHost + 'static>(host: &dyn Any, anchor: &str) -> bool {
        match host.downcast_ref::<H>() { Some(s) => <H as PopupHost>::popup(s).open_at(anchor), None => false }
    }
    fn wire_menu_button<H: PopupHost + 'static>(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
        trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| on_open(s, tx))
    }
    fn dots_menu_button<H: PopupHost + 'static>(
        p: &Pal, anchor: String, label: &'static str, size: f32, open: bool, on_open: MenuOpenCb,
    ) -> El {
        popup::dots_menu_button::<H>(p, anchor, label, size, open, move |s: &mut H, tx: &mut Tx| on_open(s, tx))
    }
    fn popup_open<H: PopupHost + 'static>(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
        if let Some(s) = host.downcast_mut::<H>() {
            popup::open(s, menu, anchor, tx, move |s: &mut H, picked: Option<&str>, tx: &mut Tx| pick(s, picked, tx));
        }
    }
    fn select<H: SettingsHost + PopupHost + 'static>(
        host: &dyn Any, p: &Pal, key: &str, label: &str, options: Vec<(String, String)>, current: &str, pick: SelectPickFn,
    ) -> El {
        match host.downcast_ref::<H>() {
            Some(s) => pages::select(s, p, key, label, options, current, pick),
            None => el(),
        }
    }
    fn ghost_button<H: SettingsHost + 'static>(
        p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: GhostPressFn,
    ) -> El {
        pages::ghost_button::<H>(p, key, label, glyph, muted, enabled, press)
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ProjectsCoreOps {
        ProjectsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            servers_switcher: servers_switcher::<H>,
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
            roles_load: roles::load,
            roles_select: roles::select,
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

    fn read_icon_patch_hook<'a>(
        color: &'a str, mime: &'static str, handle: &'a FileHandle,
    ) -> BoxFuture<'a, Option<Value>> {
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
