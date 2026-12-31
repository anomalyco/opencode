//! Safe function-pointer hook table and `settings`-owned [`ModelsCoreOps`] vtable for
//! `pages::models` on WebAssembly (`view`, `poll_impl`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`ModelsCoreOps`] and calls [`install_for`] together before Frame 0
//! on unsplit web builds, and inside the `settings` split loader (`load_settings_module`) on split
//! builds; entry points fall back to empty/no-op behavior until installed.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;

use opencode_kit::model::Model;
use opencode_ui::palette::Pal;
use opencode_ui::popup::{Menu, PopupHost};
use rune::{El, TextEdit, Tx, el};

use super::ConsoleIds;
use crate::host::SettingsHost;

type ViewHook = fn(&dyn Any, &Pal) -> El;
type PollHook = fn(&mut dyn SettingsHost, &mut Tx) -> bool;
type AsSettingsHostFn = fn(&dyn Any) -> Option<&dyn SettingsHost>;
type AsSettingsHostMutFn = fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>;
type ConsoleIdsFn = fn(&dyn SettingsHost) -> Option<ConsoleIds>;
type GroupModelsFn = for<'a, 'b> fn(&'a [Model], &'b str) -> Vec<(String, Vec<&'a Model>)>;
type TitleModelSectionFn = fn(&dyn Any, &Pal) -> El;
type SwitcherFn = fn(&dyn Any, &Pal) -> Option<El>;
type SearchFilterFn = fn(&Pal, &TextEdit) -> El;
type PopupOpenAtFn = fn(&dyn Any, &str) -> bool;
type DotsMenuOpenFn = Box<dyn Fn(&mut dyn Any, &mut Tx)>;
type DotsMenuButtonFn = fn(&Pal, String, &'static str, f32, bool, DotsMenuOpenFn) -> El;
type MenuPickFn = Box<dyn FnOnce(&mut dyn SettingsHost, Option<&str>, &mut Tx)>;
type OpenMenuFn = fn(&mut dyn Any, Menu, String, &mut Tx, MenuPickFn);

/// `Copy` table of `settings`-owned helpers invoked indirectly by `settings_models` so shared
/// `settings` functions and host-trait vtable coercions stay out of `shared.wasm`.
#[derive(Clone, Copy)]
pub struct ModelsCoreOps {
    as_settings_host: AsSettingsHostFn,
    as_settings_host_mut: AsSettingsHostMutFn,
    console_ids: ConsoleIdsFn,
    group_models: GroupModelsFn,
    title_model_section: TitleModelSectionFn,
    switcher: SwitcherFn,
    subtabs: SwitcherFn,
    search_filter: SearchFilterFn,
    popup_open_at: PopupOpenAtFn,
    dots_menu_button: DotsMenuButtonFn,
    open_menu: OpenMenuFn,
}

#[derive(Clone, Copy)]
struct ModelsHooks {
    view: ViewHook,
    poll: PollHook,
}

thread_local! {
    static HOOKS: Cell<Option<ModelsHooks>> = const { Cell::new(None) };
    static CORE_OPS: Cell<Option<ModelsCoreOps>> = const { Cell::new(None) };
}

#[inline]
pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

/// Builds the `settings`-owned [`ModelsCoreOps`] table for host `H`.
///
/// Call only from the `settings` chunk (or unsplit web startup before Frame 0).
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + PopupHost + 'static>() -> ModelsCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`ModelsCoreOps`] table (idempotent).
#[inline]
pub fn install_core_ops(ops: ModelsCoreOps) {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(ops));
    }
}

/// Installs the live `ModelsHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_models` emits no host-trait vtable relocation.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
}

#[inline]
pub(super) fn as_settings_host(host: &dyn Any) -> Option<&dyn SettingsHost> {
    match CORE_OPS.get() {
        Some(core) => (core.as_settings_host)(host),
        None => None,
    }
}

#[inline]
pub(super) fn with_settings_host(host: &dyn Any, f: impl FnOnce(&dyn SettingsHost)) {
    if let Some(h) = as_settings_host(host) {
        f(h);
    }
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
pub(super) fn console_ids(s: &dyn SettingsHost) -> Option<ConsoleIds> {
    match CORE_OPS.get() {
        Some(core) => (core.console_ids)(s),
        None => None,
    }
}

#[inline]
pub(super) fn group_models<'a>(models: &'a [Model], query: &str) -> Vec<(String, Vec<&'a Model>)> {
    match CORE_OPS.get() {
        Some(core) => (core.group_models)(models, query),
        None => Vec::new(),
    }
}

#[inline]
pub(super) fn title_model_section(host: &dyn Any, p: &Pal) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.title_model_section)(host, p),
        None => el(),
    }
}

#[inline]
pub(super) fn switcher(host: &dyn Any, p: &Pal) -> Option<El> {
    (CORE_OPS.get()?.switcher)(host, p)
}

#[inline]
pub(super) fn subtabs(host: &dyn Any, p: &Pal) -> Option<El> {
    (CORE_OPS.get()?.subtabs)(host, p)
}

#[inline]
pub(super) fn search_filter(p: &Pal, edit: &TextEdit) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.search_filter)(p, edit),
        None => el(),
    }
}

#[inline]
pub(super) fn popup_open_at(host: &dyn Any, anchor: &str) -> bool {
    match CORE_OPS.get() {
        Some(core) => (core.popup_open_at)(host, anchor),
        None => false,
    }
}

#[inline]
pub(super) fn dots_menu_button(
    p: &Pal,
    anchor: String,
    label: &'static str,
    size: f32,
    open: bool,
    on_open: DotsMenuOpenFn,
) -> El {
    match CORE_OPS.get() {
        Some(core) => (core.dots_menu_button)(p, anchor, label, size, open, on_open),
        None => el(),
    }
}

#[inline]
pub(super) fn open_menu(
    host: &mut dyn Any,
    menu: Menu,
    anchor: String,
    tx: &mut Tx,
    on_pick: MenuPickFn,
) {
    if let Some(core) = CORE_OPS.get() {
        (core.open_menu)(host, menu, anchor, tx, on_pick);
    }
}

/// No-op stub retained while `pages::project::split_bridge` still calls it (deferred behind `#73470`).
#[inline]
pub(crate) fn clear_pending_title_model_highlight() {}

/// No-op stub retained while `pages::project::split_bridge` still calls it (deferred behind `#73470`).
#[inline]
pub(crate) fn is_title_model_highlight_cancelled(_lit: bool) -> bool {
    false
}

/// No-op stub retained while `pages::project::split_bridge` still calls it (deferred behind `#73470`).
#[inline]
pub(crate) fn replay_pending_title_model_highlight(_s: &mut dyn SettingsHost, _tx: &mut Tx) -> bool {
    false
}

pub(super) fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if !has_core_ops() {
        install_core_ops(build_core_ops::<H>());
    }
    match HOOKS.get() {
        Some(hooks) => (hooks.view)(s, p),
        None => el(),
    }
}

pub(super) fn advance_poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    match HOOKS.get() {
        Some(hooks) => (hooks.poll)(s, tx),
        None => false,
    }
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use opencode_ui::popup::{self, Menu, PopupHost};
    use rune::{El, Tx, el};

    use super::{DotsMenuOpenFn, MenuPickFn, ModelsCoreOps};
    use crate::host::SettingsHost;
    use crate::pages::models::{console_ids, group_models, search_filter_impl};
    use crate::pages::{self, Page, roles, servers};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() {
            Some(s) => Some(s),
            None => None,
        }
    }

    fn as_settings_host_mut<H: SettingsHost + 'static>(
        host: &mut dyn Any,
    ) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() {
            Some(s) => Some(s),
            None => None,
        }
    }

    fn title_model_section<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> El {
        match host.downcast_ref::<H>() {
            Some(s) => roles::title_model_section(s, p),
            None => el(),
        }
    }

    fn switcher<H: SettingsHost + PopupHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        host.downcast_ref::<H>().and_then(|s| servers::switcher(s, p))
    }

    fn subtabs<H: SettingsHost + 'static>(host: &dyn Any, p: &Pal) -> Option<El> {
        host.downcast_ref::<H>().and_then(|s| pages::subtabs::models::<H>(s, p, &Page::Models))
    }

    fn popup_open_at<H: PopupHost + 'static>(host: &dyn Any, anchor: &str) -> bool {
        match host.downcast_ref::<H>() {
            Some(s) => s.popup().open_at(anchor),
            None => false,
        }
    }

    fn dots_menu_button<H: PopupHost + 'static>(
        p: &Pal,
        anchor: String,
        label: &'static str,
        size: f32,
        open: bool,
        on_open: DotsMenuOpenFn,
    ) -> El {
        popup::dots_menu_button::<H>(p, anchor, label, size, open, move |s: &mut H, tx: &mut Tx| {
            on_open(s, tx);
        })
    }

    fn open_menu<H: SettingsHost + PopupHost + 'static>(
        host: &mut dyn Any,
        menu: Menu,
        anchor: String,
        tx: &mut Tx,
        on_pick: MenuPickFn,
    ) {
        if let Some(s) = host.downcast_mut::<H>() {
            popup::open(s, menu, anchor, tx, move |s: &mut H, picked: Option<&str>, tx: &mut Tx| {
                on_pick(s, picked, tx);
            });
        }
    }

    pub(super) fn build<H: SettingsHost + PopupHost + 'static>() -> ModelsCoreOps {
        ModelsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            console_ids,
            group_models,
            title_model_section: title_model_section::<H>,
            switcher: switcher::<H>,
            subtabs: subtabs::<H>,
            search_filter: search_filter_impl::<H>,
            popup_open_at: popup_open_at::<H>,
            dots_menu_button: dots_menu_button::<H>,
            open_menu: open_menu::<H>,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use super::ModelsHooks;
    use crate::pages::models::{poll_impl, view};

    pub(super) fn build<H: 'static>() -> ModelsHooks {
        ModelsHooks {
            view: view::view_any::<H>,
            poll: poll_impl,
        }
    }
}
