//! Safe function-pointer hook table, `settings`-owned [`ModelsCoreOps`] vtable, load-state
//! tracking, and unloaded placeholder for the lazy `settings_models` WebAssembly chunk
//! (`pages::models::{view, poll_impl}`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `POPULAR`, `Folds`, `Reveal`, `ConsoleGroup`, `cancel_reveal`, `open_for_provider`,
//! `console_group`, and `group_models` stay in `settings`. `opencode-desktop` calls
//! [`install_core_ops`] and [`install_for`] synchronously before Frame 0 on unsplit web builds,
//! and installs `ModelsCoreOps` from `settings` and [`install_for`] exclusively from its
//! `settings_models` split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::Model;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::popup::{Menu, PopupHost};
use opencode_ui::widgets::{BODY, button};
use rune::{El, TextEdit, Tracked, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, Loader};

use super::ConsoleIds;
use crate::host::SettingsHost;
use crate::pages::{Page, header_with, page, resolved_page, servers};
use crate::search;

const TITLE_MODEL_TARGET: &str = "settings-title-model";
const TITLE_MODEL_ENTRY_ID: &str = "models:settings-title-model";

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_models` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal) -> El;
type PollHook = fn(&mut dyn SettingsHost, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);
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

/// One-shot capture state for a `settings-title-model` highlight started while unloaded.
///
/// `search::reveal_of` exposes only `Some(true)` (`Lit`), `Some(false)` (`Fading`), or `None`
/// (no monotonic id or start timestamp), so `saw_fading` distinguishes a brand-new `Lit` reveal
/// from the same reveal while preventing `Cancelled` states from recapturing or overwriting.
#[derive(Clone, Copy, Default, PartialEq, Eq)]
enum DeferredHighlight {
    #[default]
    None,
    Pending { stamp: u64, saw_fading: bool },
    Cancelled { saw_fading: bool },
}

thread_local! {
    static HOOKS: Cell<Option<ModelsHooks>> = const { Cell::new(None) };
    static CORE_OPS: Cell<Option<ModelsCoreOps>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
    static PENDING_TITLE_MODEL_HIGHLIGHT: Cell<DeferredHighlight> = const { Cell::new(DeferredHighlight::None) };
}

#[inline]
fn cancel_pending_highlight() {
    if let DeferredHighlight::Pending { saw_fading, .. } = PENDING_TITLE_MODEL_HIGHLIGHT.get() {
        PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::Cancelled { saw_fading });
    }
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
    if matches!(next, LoadState::Failed { .. }) {
        cancel_pending_highlight();
    }
    LOAD_STATE.set(next);
    touch_ready();
}

#[inline]
pub fn load_state() -> LoadState { LOAD_STATE.get() }
#[inline]
pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }
#[inline]
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
#[inline]
pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline]
pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

#[inline]
pub fn has_pending_view() -> bool {
    DEFERRED_RENDERED.get()
        || has_request()
        || matches!(LOAD_STATE.get(), LoadState::Loading | LoadState::Failed { stale: false })
}

pub fn take_requests() -> (bool, bool) {
    let load = LOAD_REQ.replace(false);
    let retry = RETRY_REQ.replace(false);
    (load, retry)
}

pub fn take_driver_reset() -> bool { NEEDS_DRIVER_RESET.replace(false) }

/// Clears pending load state when leaving Models or closing Settings before the chunk settles.
/// Preserves terminal `Ready` and stale-build states.
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
    cancel_pending_highlight();
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cleared_req = cleared_load || cleared_retry;
    let cur = LOAD_STATE.get();
    if matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
        || (cleared_req && cur == LoadState::Idle)
    {
        LOAD_STATE.set(LoadState::Idle);
        NEEDS_DRIVER_RESET.set(true);
        touch_ready();
    }
}

/// Clears pending state when the host window closes before the chunk settles.
pub fn reset_on_close() {
    cancel_pending();
}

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
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_DRIVER_RESET.set(false);
    set_state(LoadState::Ready);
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
    match CORE_OPS.get() {
        Some(core) => (core.switcher)(host, p),
        None => None,
    }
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

fn title_model_highlight_stamp(s: &dyn SettingsHost) -> u64 {
    let pages = s.settings_pages();
    let mut h = DefaultHasher::new();
    pages.server.key.hash(&mut h);
    pages.find.query.text.hash(&mut h);
    pages.find.selected.as_deref().hash(&mut h);
    h.finish()
}

fn note_pending_title_model_highlight(s: &dyn SettingsHost) {
    let active = search::reveal_of(s, TITLE_MODEL_TARGET);
    if s.settings().model_roles() || search::revealed_target(s) != Some(TITLE_MODEL_TARGET) {
        if active.is_none() {
            PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
        } else {
            cancel_pending_highlight();
        }
        return;
    }
    let stamp = title_model_highlight_stamp(s);
    let next = match (PENDING_TITLE_MODEL_HIGHLIGHT.get(), active) {
        (DeferredHighlight::None, Some(lit)) => {
            DeferredHighlight::Pending { stamp, saw_fading: !lit }
        }
        (DeferredHighlight::None, None) => DeferredHighlight::None,
        (DeferredHighlight::Pending { stamp: saved, saw_fading }, Some(lit)) => {
            // A single reveal only advances `Lit -> Fading -> None`, so `saw_fading && lit`
            // indicates a brand-new reveal even before `reveal_of` returns `None`.
            if saw_fading && lit {
                DeferredHighlight::Pending { stamp, saw_fading: false }
            } else if stamp != saved {
                DeferredHighlight::Cancelled { saw_fading: saw_fading || !lit }
            } else {
                DeferredHighlight::Pending { stamp: saved, saw_fading: saw_fading || !lit }
            }
        }
        (DeferredHighlight::Pending { stamp: saved, saw_fading }, None) => {
            if stamp == saved {
                DeferredHighlight::Pending { stamp: saved, saw_fading }
            } else {
                DeferredHighlight::None
            }
        }
        (DeferredHighlight::Cancelled { saw_fading }, Some(lit)) => {
            if saw_fading && lit {
                DeferredHighlight::Pending { stamp, saw_fading: false }
            } else {
                DeferredHighlight::Cancelled { saw_fading: saw_fading || !lit }
            }
        }
        (DeferredHighlight::Cancelled { .. }, None) => DeferredHighlight::None,
    };
    PENDING_TITLE_MODEL_HIGHLIGHT.set(next);
}

/// Clears a deferred `settings-title-model` highlight once `settings_projects` has replayed it.
pub(crate) fn clear_pending_title_model_highlight() {
    PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
}

/// Returns `true` when `settings_models` already cancelled the currently active
/// `settings-title-model` highlight (clearing `Cancelled` on a brand-new `Lit` reveal).
pub(crate) fn is_title_model_highlight_cancelled(lit: bool) -> bool {
    match PENDING_TITLE_MODEL_HIGHLIGHT.get() {
        DeferredHighlight::Cancelled { saw_fading } if !(saw_fading && lit) => {
            if !lit && !saw_fading {
                PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::Cancelled { saw_fading: true });
            }
            true
        }
        DeferredHighlight::Cancelled { .. } => {
            PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
            false
        }
        _ => false,
    }
}

/// Replays a Settings search or command-palette highlight for `settings-title-model` once after
/// both `settings_models` and `settings_projects` finish installing, if the highlight started
/// while the placeholder was shown and the user stayed on the same Models page/server without
/// starting another search or action.
pub(crate) fn replay_pending_title_model_highlight(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    let DeferredHighlight::Pending { stamp, .. } = PENDING_TITLE_MODEL_HIGHLIGHT.get() else {
        if matches!(PENDING_TITLE_MODEL_HIGHLIGHT.get(), DeferredHighlight::Cancelled { .. })
            && search::reveal_of(s, TITLE_MODEL_TARGET).is_none()
        {
            PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
        }
        return false;
    };
    if !s.settings_open()
        || resolved_page(s) != Page::Models
        || s.settings().model_roles()
        || title_model_highlight_stamp(s) != stamp
        || search::revealed_target(s) != Some(TITLE_MODEL_TARGET)
    {
        PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
        return false;
    }
    if !crate::pages::project::split_bridge::is_ready() {
        return false;
    }
    PENDING_TITLE_MODEL_HIGHLIGHT.set(DeferredHighlight::None);
    let Some(entry) = search::find_by_id(s, TITLE_MODEL_ENTRY_ID) else {
        return false;
    };
    let (focused, collapsed, from_rail, highlighted) = {
        let find = &s.settings_pages().find;
        (
            find.query.focused,
            find.collapsed_narrow,
            find.selected.as_deref() == Some(TITLE_MODEL_ENTRY_ID),
            find.highlighted.clone(),
        )
    };
    if from_rail {
        search::open(s, &entry, tx);
        let find = &mut s.settings_pages_mut().find;
        find.query.focused = focused;
        find.collapsed_narrow = collapsed;
        find.highlighted = highlighted;
        return true;
    }
    if focused {
        return false;
    }
    search::reveal(s, &entry, tx);
    true
}

pub(super) fn view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal) -> El {
    if !has_core_ops() {
        install_core_ops(build_core_ops::<H>());
    }
    match HOOKS.get() {
        Some(hooks) => (hooks.view)(s, p),
        None => {
            DEFERRED_RENDERED.set(true);
            subscribe_ready();
            request_load();
            let state = LOAD_STATE.get();
            if matches!(state, LoadState::Idle | LoadState::Loading) {
                note_pending_title_model_highlight(s);
            }
            fallback_view(s, p, state)
        }
    }
}

pub(super) fn advance_poll(s: &mut dyn SettingsHost, tx: &mut Tx) -> bool {
    match HOOKS.get() {
        Some(hooks) => (hooks.poll)(s, tx),
        None => false,
    }
}

fn fallback_view<H: SettingsHost + PopupHost + 'static>(s: &H, p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-models-split-reload")
            } else {
                (t!("common.retry"), "settings-models-split-retry")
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
                .key("settings-models-split-failed")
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
            .key("settings-models-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key("settings-models")
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    page(
        p,
        "settings-models-page",
        header_with(p, t!("settings.models.title"), t!("settings.models.description"), servers::switcher(s, p)),
        card,
    )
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
    use crate::pages::{roles, servers};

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
        match host.downcast_ref::<H>() {
            Some(s) => servers::switcher(s, p),
            None => None,
        }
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
