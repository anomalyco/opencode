//! Safe function-pointer hook table, load-state tracking, and unloaded placeholder for the lazy
//! `settings_shortcuts` WebAssembly chunk (`pages::shortcuts` editor view, command rows, terminal
//! leader card, conflict detection, key-capture dispatch, and binding updates).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-settings` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `cache::cached_entries` and `run_bound` stay eager so global Settings search and custom command
//! shortcuts execute without fetching the chunk. `opencode-desktop` calls [`install_for`]
//! synchronously before Frame 0 on unsplit web builds and exclusively from its `settings_shortcuts`
//! split loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::borrow::Cow;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_ui::keymap::Section;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{BODY, button};
use rune::{Chord, El, Icon, KeyBindings, KeyEvent, TextEdit, Tracked, Tx, col, el, row, text};
use rune_kit::{ButtonVariant, Loader};

use super::cache::CachedEntries;
use super::{Capture, Effect, Event};
use crate::Settings;
use crate::host::SettingsHost;
use crate::pages::{self, header, page};

/// Load lifecycle mirrored from `opencode-desktop`'s `settings_shortcuts` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

type ViewHook = fn(&dyn Any, &Pal) -> El;
type BindHook = fn(&mut dyn SettingsHost, &str, &str);
type ResetOneHook = fn(&mut dyn SettingsHost, &str);
type ResetHook = fn(&mut dyn SettingsHost);
type KeyHook = fn(&mut dyn SettingsHost, &KeyEvent, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);
type ChangeSettingsFn = fn(&mut dyn SettingsHost, &mut dyn FnMut(&mut Settings));
type FilterFieldFn = fn(&mut pages::State) -> &mut TextEdit;
type FilterFieldWithFn = fn(&Pal, &str, &str, &TextEdit, FilterFieldFn, Option<El>) -> El;
type GhostButtonFn =
    fn(&Pal, &str, &str, Option<&'static Icon>, bool, bool, fn(&mut dyn SettingsHost, &mut Tx)) -> El;

/// `Copy` vtable of `settings`-resident helpers and host coercions installed once `settings`
/// loads, so `settings_shortcuts` keeps no direct call edges into shared chrome helpers,
/// `change_settings`, eager cache/capture routines, or `<H as SettingsHost>` vtables.
#[derive(Clone, Copy)]
pub struct ShortcutsCoreOps {
    as_settings_host: fn(&dyn Any) -> Option<&dyn SettingsHost>,
    as_settings_host_mut: fn(&mut dyn Any) -> Option<&mut dyn SettingsHost>,
    change_settings: ChangeSettingsFn,
    cached_entries: fn(&dyn SettingsHost) -> CachedEntries,
    default_bindings_for: fn(&dyn SettingsHost, &str) -> Option<KeyBindings>,
    section_index: fn(Section) -> usize,
    capture_step: fn(&mut Capture, Event) -> Vec<Effect>,
    capture_button_key: fn(&str) -> Cow<'static, str>,
    has_leader_modifier: fn(Chord) -> bool,
    cancel_on_input_focus: fn(&mut dyn SettingsHost, &mut Tx),
    reveal_stamp: fn(&dyn SettingsHost) -> Option<(&str, bool)>,
    pal_key: fn(&Pal) -> (usize, u64, bool, bool, bool, u16),
    compact: fn() -> bool,
    header_beside: fn(&Pal, &str, &str, El) -> El,
    section: fn(&Pal, &str, Option<&str>, El) -> El,
    page: fn(&Pal, &str, El, El) -> El,
    ghost_button: GhostButtonFn,
    filter_clear_face: fn(&Pal, bool) -> El,
    filter_box: fn(&Pal, &str, bool, bool, El, Option<El>, Option<El>) -> El,
    filter_field_with: FilterFieldWithFn,
    tab_no_results: fn(&Pal, &str, &str) -> El,
    revealable: fn(&dyn SettingsHost, &Pal, &str, f32, El) -> El,
    revealed: fn(&Pal, Option<bool>, f32, El) -> El,
}

#[derive(Clone, Copy)]
struct ShortcutsHooks {
    view: ViewHook,
    bind: BindHook,
    reset_one: ResetOneHook,
    reset: ResetHook,
    key: KeyHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<ShortcutsCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<ShortcutsHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static NEEDS_DRIVER_RESET: Cell<bool> = const { Cell::new(false) };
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
pub fn load_state() -> LoadState {
    LOAD_STATE.get()
}

#[inline]
pub fn is_ready() -> bool {
    HOOKS.get().is_some()
}

#[inline]
pub fn has_request() -> bool {
    LOAD_REQ.get() || RETRY_REQ.get()
}

#[inline]
pub fn has_deferred() -> bool {
    DEFERRED_RENDERED.get()
}

#[inline]
pub fn take_deferred() -> bool {
    DEFERRED_RENDERED.replace(false)
}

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

pub fn take_driver_reset() -> bool {
    NEEDS_DRIVER_RESET.replace(false)
}

/// Clears pending load state when leaving Shortcuts or closing Settings before the chunk settles.
/// Preserves terminal `Ready` and stale-build states.
pub fn cancel_pending() {
    DEFERRED_RENDERED.set(false);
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

/// Builds the `settings`-owned [`ShortcutsCoreOps`] table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: SettingsHost + 'static>() -> ShortcutsCoreOps {
    core_ops::build::<H>()
}

/// Registers the `settings`-owned [`ShortcutsCoreOps`] table (idempotent; first install wins).
#[inline]
pub fn install_core_ops(ops: ShortcutsCoreOps) {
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
pub(super) fn change_settings(host: &mut dyn SettingsHost, f: impl FnOnce(&mut Settings)) {
    if let Some(core) = CORE_OPS.get() {
        let mut f = Some(f);
        let mut cb = |x: &mut Settings| {
            if let Some(f) = f.take() { f(x); }
        };
        (core.change_settings)(host, &mut cb);
    }
}
#[inline]
pub(super) fn cached_entries(s: &dyn SettingsHost) -> Option<CachedEntries> {
    match CORE_OPS.get() { Some(core) => Some((core.cached_entries)(s)), None => None }
}
#[inline]
pub(super) fn default_bindings_for(s: &dyn SettingsHost, id: &str) -> Option<KeyBindings> {
    match CORE_OPS.get() { Some(core) => (core.default_bindings_for)(s, id), None => None }
}
#[inline]
pub(super) fn section_index(section: Section) -> usize {
    match CORE_OPS.get() { Some(core) => (core.section_index)(section), None => 0 }
}
#[inline]
pub(super) fn capture_step(capture: &mut Capture, event: Event) -> Vec<Effect> {
    match CORE_OPS.get() { Some(core) => (core.capture_step)(capture, event), None => Vec::new() }
}
#[inline]
pub(super) fn capture_button_key(id: &str) -> Cow<'static, str> {
    match CORE_OPS.get() { Some(core) => (core.capture_button_key)(id), None => Cow::Borrowed("") }
}
#[inline]
pub(super) fn has_leader_modifier(chord: Chord) -> bool {
    match CORE_OPS.get() { Some(core) => (core.has_leader_modifier)(chord), None => false }
}
#[inline]
pub(super) fn cancel_on_input_focus(s: &mut dyn SettingsHost, tx: &mut Tx) {
    if let Some(core) = CORE_OPS.get() { (core.cancel_on_input_focus)(s, tx); }
}
#[inline]
pub(super) fn reveal_stamp(s: &dyn SettingsHost) -> Option<(&str, bool)> {
    match CORE_OPS.get() { Some(core) => (core.reveal_stamp)(s), None => None }
}
#[inline]
pub(super) fn pal_key(p: &Pal) -> (usize, u64, bool, bool, bool, u16) {
    match CORE_OPS.get() { Some(core) => (core.pal_key)(p), None => (0, 0, false, false, false, 0) }
}
#[inline]
pub(super) fn compact() -> bool {
    match CORE_OPS.get() { Some(core) => (core.compact)(), None => false }
}
#[inline]
pub(super) fn header_beside(p: &Pal, title: &str, description: &str, action: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.header_beside)(p, title, description, action), None => el() }
}
#[inline]
pub(super) fn section(p: &Pal, key: &str, title: Option<&str>, content: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.section)(p, key, title, content), None => el() }
}
#[inline]
pub(super) fn page_ops(p: &Pal, key: &str, head: El, body: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.page)(p, key, head, body), None => el() }
}
#[inline]
pub(super) fn ghost_button(
    p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: fn(&mut dyn SettingsHost, &mut Tx),
) -> El {
    match CORE_OPS.get() { Some(core) => (core.ghost_button)(p, key, label, glyph, muted, enabled, press), None => el() }
}
#[inline]
pub(super) fn filter_clear_face(p: &Pal, inset_right: bool) -> El {
    match CORE_OPS.get() { Some(core) => (core.filter_clear_face)(p, inset_right), None => el() }
}
#[inline]
pub(super) fn filter_box(p: &Pal, key: &str, focused: bool, typed: bool, input: El, clear: Option<El>, trailing: Option<El>) -> El {
    match CORE_OPS.get() { Some(core) => (core.filter_box)(p, key, focused, typed, input, clear, trailing), None => el() }
}
#[inline]
pub(super) fn filter_field_with(
    p: &Pal, key: &str, placeholder: &str, edit: &TextEdit, field: FilterFieldFn, trailing: Option<El>,
) -> El {
    match CORE_OPS.get() { Some(core) => (core.filter_field_with)(p, key, placeholder, edit, field, trailing), None => el() }
}
#[inline]
pub(super) fn tab_no_results(p: &Pal, key: &str, query: &str) -> El {
    match CORE_OPS.get() { Some(core) => (core.tab_no_results)(p, key, query), None => el() }
}
#[inline]
pub(super) fn revealable(s: &dyn SettingsHost, p: &Pal, target: &str, inset: f32, item: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.revealable)(s, p, target, inset, item), None => item }
}
#[inline]
pub(super) fn revealed(p: &Pal, lit: Option<bool>, inset: f32, item: El) -> El {
    match CORE_OPS.get() { Some(core) => (core.revealed)(p, lit, inset, item), None => item }
}

/// Installs the live `ShortcutsHooks` table (idempotent) for host `H`.
///
/// Bounds `H: 'static` only so `settings_shortcuts` emits no host-trait vtable relocation.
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

pub(super) fn view<H: SettingsHost + 'static>(s: &H, p: &Pal) -> El {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view)(s, p);
    }
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load();
    fallback_view::<H>(p, LOAD_STATE.get())
}

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn bind(s: &mut dyn SettingsHost, id: &str, spec: &str) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.bind)(s, id, spec);
    }
}

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn reset_one(s: &mut dyn SettingsHost, id: &str) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.reset_one)(s, id);
    }
}

/// Internal Shortcuts-UI callback (`0` external callers); reachable only once the
/// `settings_shortcuts` chunk loads, so it no-ops if invoked pre-load (matching `worktrees`).
pub(super) fn reset(s: &mut dyn SettingsHost) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.reset)(s);
    }
}

/// Forwards active shortcut capture keys once loaded, or resets any unsettled pre-load recording,
/// key-search, or conflict state to [`Capture::Idle`] without fetching the chunk.
pub(super) fn key(s: &mut dyn SettingsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.key)(s, ev, tx);
    }
    let pages = s.settings_pages();
    let capturing = pages.shortcuts.capture.is_capturing();
    let conflicting = pages.shortcuts.capture.is_conflicting();
    if !capturing && !conflicting {
        return false;
    }
    let editing = pages.shortcuts.filter.focused || pages.find.query.focused || tx.text_focused();
    tx.instant();
    s.settings_pages_mut().shortcuts.capture = Capture::Idle;
    !editing || capturing
}

fn fallback_view<H: SettingsHost + 'static>(p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let (action_label, action_key) = if stale {
                (t!("rune.plugins.reload"), "settings-shortcuts-split-reload")
            } else {
                (t!("common.retry"), "settings-shortcuts-split-retry")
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
                .key("settings-shortcuts-split-failed")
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
            .key("settings-shortcuts-split-loading")
            .role("status")
            .w_full()
            .gap(8.0)
            .center_y()
            .child(Loader::new().size(14.0).build(k))
            .child(text(t!("common.loading")).font(BODY).color(p.muted)),
    };
    let pad = if crate::rows_wrap() { 14.0 } else { 16.0 };
    let card = col()
        .key("settings-shortcuts")
        .w_full()
        .padding(pad)
        .radius(8.0)
        .fill(p.layer1)
        .box_shadow(Pal::ring_in(p.border))
        .child(content);
    page(
        p,
        "settings-shortcuts-page",
        header(p, t!("settings.shortcuts.title"), t!("settings.shortcuts.description")),
        card,
    )
}

/// `settings`-owned core bindings reachable exclusively through [`build_core_ops`].
mod core_ops {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{El, Icon, Tx};

    use super::ShortcutsCoreOps;
    use crate::host::SettingsHost;
    use crate::pages::shortcuts::{self, Capture, cache, machine};
    use crate::{Settings, pages, search};

    fn as_settings_host<H: SettingsHost + 'static>(host: &dyn Any) -> Option<&dyn SettingsHost> {
        match host.downcast_ref::<H>() { Some(s) => Some(s), None => None }
    }
    fn as_settings_host_mut<H: SettingsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn SettingsHost> {
        match host.downcast_mut::<H>() { Some(s) => Some(s), None => None }
    }
    fn change_settings(host: &mut dyn SettingsHost, f: &mut dyn FnMut(&mut Settings)) {
        crate::change_settings(host, |x| f(x));
    }
    fn ghost_button<H: SettingsHost + 'static>(
        p: &Pal, key: &str, label: &str, glyph: Option<&'static Icon>, muted: bool, enabled: bool, press: fn(&mut dyn SettingsHost, &mut Tx),
    ) -> El {
        pages::ghost_button::<H>(p, key, label, glyph, muted, enabled, press)
    }

    pub(super) fn build<H: SettingsHost + 'static>() -> ShortcutsCoreOps {
        ShortcutsCoreOps {
            as_settings_host: as_settings_host::<H>,
            as_settings_host_mut: as_settings_host_mut::<H>,
            change_settings,
            cached_entries: cache::cached_entries,
            default_bindings_for: cache::default_bindings_for,
            section_index: cache::section_index,
            capture_step: Capture::step,
            capture_button_key: machine::capture_button_key,
            has_leader_modifier: machine::has_leader_modifier,
            cancel_on_input_focus: shortcuts::cancel_on_input_focus,
            reveal_stamp: search::reveal_stamp,
            pal_key: pages::pal_key,
            compact: crate::compact,
            header_beside: pages::header_beside,
            section: pages::section,
            page: pages::page,
            ghost_button: ghost_button::<H>,
            filter_clear_face: pages::filter_clear_face,
            filter_box: pages::filter_box,
            filter_field_with: pages::filter_field_with::<H>,
            tab_no_results: pages::tab_no_results,
            revealable: pages::revealable,
            revealed: pages::revealed,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use super::ShortcutsHooks;
    use crate::pages::shortcuts::{bind_impl, key_impl, render, reset_impl, reset_one_impl};

    pub(super) fn build<H: 'static>() -> ShortcutsHooks {
        ShortcutsHooks {
            view: render::view_any::<H>,
            bind: bind_impl,
            reset_one: reset_one_impl,
            reset: reset_impl,
            key: key_impl,
        }
    }
}
