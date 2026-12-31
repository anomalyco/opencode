//! Safe function-pointer hook table and [`WorktreesCoreOps`] vtable for `pages::worktrees` on
//! WebAssembly (view, toolbar, project filter, delete confirmation dialog, delete state machine
//! runtime, and server inspection).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`WorktreesCoreOps`] and calls [`install_for`] together before
//! Frame 0 on unsplit web builds, and inside the `settings` split loader (`load_settings_module`)
//! on split builds; entry points fall back to empty/no-op behavior until installed.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_kit::async_task::BoxFuture;
use opencode_kit::client::Server;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{Menu, PopupHost};
use rune::{Cx, El, Tx, el};

use super::delete::{Event, Inspection};
use super::list::Worktree;
use crate::host::SettingsHost;

type ViewForHook = fn(&dyn Any, &Pal, Option<&str>) -> El;
type DialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type RelativeTimeHook = fn(i64, i64) -> String;
type InspectHook =
    for<'a> fn(&'a Server, &'a str, &'a str, Option<&'a str>, bool) -> BoxFuture<'a, Option<Inspection>>;
type DispatchHook = fn(&mut dyn SettingsHost, Event);
type PollHook = fn(&mut dyn SettingsHost, &mut Tx) -> bool;

pub(super) type MenuOpenCb = Box<dyn Fn(&mut dyn Any, &mut Tx)>;
pub(super) type MenuPickCb = Box<dyn FnOnce(&mut dyn Any, Option<&str>, &mut Tx)>;
pub(super) type ClosePressCb = Box<dyn Fn(&mut dyn SettingsHost, &mut Tx)>;

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_worktrees` keeps no direct call edges into shared chrome helpers or
/// `<H as SettingsHost>` / `<H as PopupHost>` vtables.
#[derive(Clone, Copy)]
pub struct WorktreesCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    servers_switcher: fn(&dyn Any, &Pal) -> Option<El>,
    subtabs: fn(&Pal) -> El,
    menu_open: fn(&dyn Any, &str) -> bool,
    wire_menu_button: fn(El, String, MenuOpenCb) -> El,
    popup_open: fn(&mut dyn Any, Menu, String, &mut Tx, MenuPickCb),
    project_menu: fn(&dyn Any, &Pal, Option<&str>) -> Option<El>,
    selection: fn(&dyn SettingsHost, Option<&str>) -> Option<String>,
    worktrees: fn(&dyn SettingsHost, Option<&str>) -> Vec<Worktree>,
    rows_wrap: fn() -> bool,
    header_with: fn(&Pal, &str, &str, Option<El>) -> El,
    page: fn(&Pal, &str, El, El) -> El,
    dialog_close_button: fn(&Pal, &'static str, ClosePressCb) -> El,
}

#[derive(Clone, Copy)]
struct WorktreesHooks {
    view_for: ViewForHook,
    dialog: DialogHook,
    relative_time: RelativeTimeHook,
    inspect_on_server: InspectHook,
    dispatch: DispatchHook,
    poll: PollHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<WorktreesCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<WorktreesHooks>> = const { Cell::new(None) };
}

/// Builds the `settings`-owned [`WorktreesCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + PopupHost + 'static>() -> WorktreesCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`WorktreesCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: WorktreesCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Returns `true` once [`install_core_ops`] has populated the `settings`-owned helper table.
#[inline]
pub fn has_core_ops() -> bool {
    CORE_OPS.get().is_some()
}

#[inline]
pub(super) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() { Some(core) => (core.as_settings_host)(host), None => None }
}
#[inline]
pub(super) fn with_settings_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn SettingsHost)) {
    if let Some(core) = CORE_OPS.get()
        && let Some(h) = (core.as_settings_host_mut)(host)
    {
        f(h);
    }
}
#[inline]
pub(super) fn servers_switcher(host: &dyn Any, p: &Pal) -> Option<El> {
    (CORE_OPS.get()?.servers_switcher)(host, p)
}
#[inline]
pub(super) fn subtabs(p: &Pal) -> Option<El> {
    Some((CORE_OPS.get()?.subtabs)(p))
}
#[inline]
pub(super) fn menu_open(host: &dyn Any, anchor: &str) -> bool {
    match CORE_OPS.get() { Some(core) => (core.menu_open)(host, anchor), None => false }
}
#[inline]
pub(super) fn wire_menu_button(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
    match CORE_OPS.get() { Some(core) => (core.wire_menu_button)(trigger, anchor, on_open), None => trigger }
}
#[inline]
pub(super) fn popup_open(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
    if let Some(core) = CORE_OPS.get() { (core.popup_open)(host, menu, anchor, tx, pick); }
}
#[inline]
pub(super) fn project_menu(host: &dyn Any, p: &Pal, selected: Option<&str>) -> Option<El> {
    match CORE_OPS.get() { Some(core) => (core.project_menu)(host, p, selected), None => None }
}
#[inline]
pub(super) fn selection(s: &dyn SettingsHost, only: Option<&str>) -> Option<String> {
    match CORE_OPS.get() { Some(core) => (core.selection)(s, only), None => None }
}
#[inline]
pub(super) fn worktrees(s: &dyn SettingsHost, only: Option<&str>) -> Vec<Worktree> {
    match CORE_OPS.get() { Some(core) => (core.worktrees)(s, only), None => Vec::new() }
}
#[inline]
pub(super) fn rows_wrap() -> bool {
    match CORE_OPS.get() { Some(core) => (core.rows_wrap)(), None => false }
}
#[inline]
pub(super) fn header_with_ops(p: &Pal, title: &str, description: &str, actions: Option<El>) -> El {
    match CORE_OPS.get() { Some(core) => (core.header_with)(p, title, description, actions), None => el() }
}
#[inline]
pub(super) fn page_ops(p: &Pal, key: &str, head: El, body: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.page)(p, key, head, body), None => el() }
}
#[inline]
pub(super) fn dialog_close_button(p: &Pal, key: &'static str, press: ClosePressCb) -> El {
    match CORE_OPS.get() { Some(core) => (core.dialog_close_button)(p, key, press), None => el() }
}

/// Installs the live `WorktreesHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_worktrees` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
}

pub(super) fn view_for<H: SettingsHost + PopupHost + 'static>(
    s: &H,
    p: &Pal,
    only: Option<&str>,
) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view_for)(s, p, only);
    }
    el()
}

pub(super) fn dialog<H: SettingsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.dialog)(s, p, cx);
    }
    Vec::new()
}

pub(super) fn relative_time(now: i64, then: i64) -> String {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.relative_time)(now, then);
    }
    String::new()
}

pub(super) async fn inspect_on_server(
    srv: &Server,
    directory: &str,
    project_worktree: &str,
    active: Option<&str>,
    linked: bool,
) -> Option<Inspection> {
    let fut = HOOKS
        .get()
        .map(|hooks| (hooks.inspect_on_server)(srv, directory, project_worktree, active, linked));
    match fut {
        Some(fut) => fut.await,
        None => None,
    }
}

pub(super) fn dispatch(s: &mut dyn SettingsHost, event: Event) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.dispatch)(s, event);
    }
}

pub(super) fn poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.poll)(s, tx);
    }
    false
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{self, Menu, MenuButton as _, PopupHost};
    use rune::{El, Tx};

    use super::{ClosePressCb, MenuOpenCb, MenuPickCb, WorktreesCoreOps};
    use crate::host::SettingsHost;
    use crate::pages::worktrees::{filter, list};
    use crate::pages::{self, servers};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() { Some(s) => Some(s), None => None }
    }
    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() { Some(s) => Some(s), None => None }
    }
    fn servers_switcher<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        host.downcast_ref::<H>().and_then(|s| servers::switcher(s, p))
    }
    fn subtabs<H: SettingsHost + 'static>(p: &Pal) -> El {
        pages::subtabs::projects::<H>(p, &pages::Page::Worktrees)
    }
    fn menu_open<H: PopupHost + 'static>(host: &dyn Any, anchor: &str) -> bool {
        match host.downcast_ref::<H>() { Some(s) => <H as PopupHost>::popup(s).open_at(anchor), None => false }
    }
    fn wire_menu_button<H: PopupHost + 'static>(trigger: El, anchor: String, on_open: MenuOpenCb) -> El {
        trigger.menu_button(anchor, move |s: &mut H, tx: &mut Tx| on_open(s, tx))
    }
    fn popup_open<H: PopupHost + 'static>(host: &mut dyn Any, menu: Menu, anchor: String, tx: &mut Tx, pick: MenuPickCb) {
        if let Some(s) = host.downcast_mut::<H>() {
            popup::open(s, menu, anchor, tx, move |s: &mut H, picked: Option<&str>, tx: &mut Tx| pick(s, picked, tx));
        }
    }
    fn project_menu<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal, selected: Option<&str>) -> Option<El> {
        match host.downcast_ref::<H>() { Some(s) => filter::project_menu(s, p, selected), None => None }
    }
    fn dialog_close_button<H: SettingsHost + 'static>(p: &Pal, key: &'static str, press: ClosePressCb) -> El {
        crate::dialog_close_button::<H>(p, key, move |s: &mut H, tx: &mut Tx| press(s, tx))
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> WorktreesCoreOps {
        WorktreesCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            servers_switcher: servers_switcher::<H>,
            subtabs: subtabs::<H>,
            menu_open: menu_open::<H>,
            wire_menu_button: wire_menu_button::<H>,
            popup_open: popup_open::<H>,
            project_menu: project_menu::<H>,
            selection: list::selection,
            worktrees: list::worktrees,
            rows_wrap: crate::rows_wrap,
            header_with: pages::header_with,
            page: pages::page,
            dialog_close_button: dialog_close_button::<H>,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_kit::async_task::BoxFuture;
    use opencode_kit::client::Server;
    use opencode_ui::palette::Pal;
    use rune::{Cx, El};

    use super::WorktreesHooks;
    use crate::pages::worktrees::delete::Inspection;
    use crate::pages::worktrees::{dialog, inspect, runtime, view_for_any};

    fn dialog_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let Some(cx) = cx.downcast_ref::<Cx<H>>() else {
            return Vec::new();
        };
        dialog::dialog_any::<H>(host, p, cx)
    }

    fn inspect_hook<'a>(
        srv: &'a Server,
        directory: &'a str,
        project_worktree: &'a str,
        active: Option<&'a str>,
        linked: bool,
    ) -> BoxFuture<'a, Option<Inspection>> {
        Box::pin(inspect::inspect_on_server(srv, directory, project_worktree, active, linked))
    }

    pub(super) fn build<H: 'static>() -> WorktreesHooks {
        WorktreesHooks {
            view_for: view_for_any::<H>,
            dialog: dialog_hook::<H>,
            relative_time: inspect::relative_time,
            inspect_on_server: inspect_hook,
            dispatch: runtime::dispatch,
            poll: runtime::poll,
        }
    }
}
