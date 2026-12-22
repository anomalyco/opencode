//! Safe function-pointer hook table, `automations`-owned [`InspectorCoreOps`] vtable, load-state
//! tracking, and unloaded fallbacks for the lazy `automations_inspector` WebAssembly chunk
//! (`detail` and `delete_dialog`).
//!
//! `source::mutate` execution belongs to the parent `automations` chunk; [`InspectorCoreOps`]
//! keeps `mutate` (dispatched via `run_mutate`) so `automations_inspector` can invoke it without
//! pulling `source::mutate` into `shared.wasm`.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-automations` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` installs [`InspectorCoreOps`] via [`build_core_ops`] / [`install_core_ops`]
//! from the `automations` chunk (or eagerly before Frame 0 on unsplit web builds) and calls
//! [`install_for`] exclusively from its `automations_inspector` loader (or eagerly before Frame 0
//! on unsplit web builds).

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::model::{AutomationAction, AutomationInfo};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal};
use rune::{Color, Cx, Direction, El, Icon, TextStyle, Tracked, Tx, col, row, spacer, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Loader};

use crate::detail::EntryAction;
pub use crate::edit::split_bridge::LoadState;
use crate::parts::Section;
use crate::source::{Entry, Operation};
use crate::{AutomationsHost, delete_modal_open};

type InspectorHook = fn(&dyn Any, &Pal, &Rc<Entry>, bool, f32) -> El;
type DeleteDialogHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type ReloadHook = fn(&mut dyn Any);
type CancelDeleteHook = fn(&mut dyn Any, &mut Tx);
type MutateFn = fn(&mut dyn AutomationsHost, &Entry, Operation, &mut Tx);
type FindEntryFn = fn(&dyn AutomationsHost, &str, &ServerKey, &str) -> Option<Rc<Entry>>;
type EntryActionFn = fn(&mut dyn AutomationsHost, &Entry, EntryAction, &mut Tx);
type WireEntryButtonFn = fn(Button, &Rc<Entry>, EntryAction, EntryActionFn) -> Button;
type AskDeleteFn = fn(&mut dyn AutomationsHost, String, ServerKey, String, String);
type ConfirmDeleteFn = fn(&mut dyn AutomationsHost, &str, &ServerKey, &str, &mut Tx);

/// `Copy` table of `automations`-owned helpers and host coercions installed once `automations`
/// loads, so `automations_inspector` keeps zero direct edges to shared `parts`, `format`, `list`,
/// `source::entries`, `source::mutate`, `BTreeMap<ServerKey, ServerState>`, `edit`, `DeleteModal`
/// or `Rc<Entry>` drop glue, or `<H as AutomationsHost>` vtables.
#[derive(Clone, Copy)]
pub struct InspectorCoreOps {
    as_host: fn(&dyn Any) -> Option<&dyn AutomationsHost>,
    as_host_mut: fn(&mut dyn Any) -> Option<&mut dyn AutomationsHost>,
    find_entry: FindEntryFn,
    is_running: fn(&dyn AutomationsHost, &Entry) -> bool,
    action_icon: fn(&AutomationAction) -> &'static Icon,
    entry_action_body: fn(&Entry) -> Rc<str>,
    rule: fn(&Pal) -> El,
    selectable_text: fn(Rc<str>, TextStyle, Color, Direction) -> El,
    session_link: fn(&Pal, &str, ServerKey, &str, String, TextStyle) -> El,
    copy_path_button: fn(&dyn Any, &Pal, &str, String, String) -> El,
    render_section: fn(Section, &dyn Any, &Pal, &str) -> El,
    at_trigger_instant: fn(&AutomationInfo) -> Option<i64>,
    format_date: fn(i64) -> String,
    instant_zone_tooltip: fn(i64, &str) -> (String, Option<String>),
    relative_time: fn(i64, i64) -> String,
    edit_open: fn(&mut dyn AutomationsHost, &Entry),
    cancel_delete: fn(&mut dyn AutomationsHost, &mut Tx) -> bool,
    wire_entry_button: WireEntryButtonFn,
    ask_delete: AskDeleteFn,
    confirm_delete: ConfirmDeleteFn,
    mutate: MutateFn,
}

#[derive(Clone, Copy)]
struct InspectorHooks {
    inspector: InspectorHook,
    delete_dialog: DeleteDialogHook,
}

thread_local! {
    static CORE_OPS: Cell<Option<InspectorCoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<InspectorHooks>> = const { Cell::new(None) };
    static READY: Tracked<()> = Tracked::new(());
    static STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<ReloadHook>> = const { Cell::new(None) };
    static HOST_CANCEL_DELETE: Cell<Option<CancelDeleteHook>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static NEEDS_RESET: Cell<bool> = const { Cell::new(false) };
    static INSPECTOR_DEMAND: Cell<bool> = const { Cell::new(false) };
    static DELETE_DEMAND: Cell<bool> = const { Cell::new(false) };
}

fn touch_ready() { READY.with(|r| Tracked::touch(r)); }
fn subscribe_ready() { READY.with(|r| Tracked::token(r).record()); }
fn wake_host() { if let Some(wake) = HOST_WAKE.get() { wake(); } }

fn arm_retry() -> bool {
    if !matches!(STATE.get(), LoadState::Failed { stale: false }) { return false; }
    let prev_retry = RETRY_REQ.replace(true);
    let prev_load = LOAD_REQ.replace(true);
    !prev_retry || !prev_load
}

fn request_load_idle() {
    if STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) { wake_host(); }
}

fn clear_and_maybe_reset(notify: bool) {
    let cleared_load = LOAD_REQ.replace(false);
    let cleared_retry = RETRY_REQ.replace(false);
    let cur = STATE.get();
    let should_reset = matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
        || ((cleared_load || cleared_retry) && cur == LoadState::Idle);
    if should_reset {
        STATE.set(LoadState::Idle);
        NEEDS_RESET.set(true);
        if notify { touch_ready(); }
    }
}

/// Builds the `automations`-owned helper table for host `H`.
#[inline(never)]
pub fn build_core_ops<H: AutomationsHost + 'static>() -> InspectorCoreOps { core_cold::build::<H>() }

/// Installs `ops` for subsequent `automations_inspector` calls (idempotent; first install wins).
pub fn install_core_ops(ops: InspectorCoreOps) { if CORE_OPS.get().is_none() { CORE_OPS.set(Some(ops)); } }

/// Returns `true` once [`install_core_ops`] has populated the `automations`-owned helper table.
#[inline]
pub fn has_core_ops() -> bool { CORE_OPS.get().is_some() }

pub(crate) fn as_host(host: &dyn Any) -> Option<&dyn AutomationsHost> { match CORE_OPS.get() { Some(c) => (c.as_host)(host), None => None } }
fn as_host_mut(host: &mut dyn Any) -> Option<&mut dyn AutomationsHost> { match CORE_OPS.get() { Some(c) => (c.as_host_mut)(host), None => None } }
pub(crate) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn AutomationsHost)) { if let Some(h) = as_host_mut(host) { f(h); } }
pub(crate) fn find_entry(s: &dyn AutomationsHost, key: &str, server: &ServerKey, id: &str) -> Option<Rc<Entry>> { match CORE_OPS.get() { Some(c) => (c.find_entry)(s, key, server, id), None => None } }
pub(crate) fn is_running(s: &dyn AutomationsHost, entry: &Entry) -> bool { match CORE_OPS.get() { Some(c) => (c.is_running)(s, entry), None => false } }
pub(crate) fn action_icon(action: &AutomationAction) -> &'static Icon { match CORE_OPS.get() { Some(c) => (c.action_icon)(action), None => &crate::CLOCK } }
pub(crate) fn entry_action_body(entry: &Entry) -> Rc<str> { match CORE_OPS.get() { Some(c) => (c.entry_action_body)(entry), None => Rc::from("") } }
pub(crate) fn rule(p: &Pal) -> El { match CORE_OPS.get() { Some(c) => (c.rule)(p), None => rune::el() } }
pub(crate) fn selectable_text(body: Rc<str>, style: TextStyle, color: Color, dir: Direction) -> El { match CORE_OPS.get() { Some(c) => (c.selectable_text)(body, style, color, dir), None => rune::el() } }
pub(crate) fn session_link(p: &Pal, key: &str, server: ServerKey, id: &str, title: String, font: TextStyle) -> El { match CORE_OPS.get() { Some(c) => (c.session_link)(p, key, server, id, title, font), None => rune::el() } }
pub(crate) fn copy_path_button(host: &dyn Any, p: &Pal, id: &str, shown: String, full_path: String) -> El { match CORE_OPS.get() { Some(c) => (c.copy_path_button)(host, p, id, shown, full_path), None => rune::el() } }
pub(crate) fn render_section(section: Section, host: &dyn Any, p: &Pal, id: &str) -> El { match CORE_OPS.get() { Some(c) => (c.render_section)(section, host, p, id), None => rune::el() } }
pub(crate) fn at_trigger_instant(row: &AutomationInfo) -> Option<i64> { match CORE_OPS.get() { Some(c) => (c.at_trigger_instant)(row), None => None } }
pub(crate) fn format_date(at_ms: i64) -> String { match CORE_OPS.get() { Some(c) => (c.format_date)(at_ms), None => String::new() } }
pub(crate) fn instant_zone_tooltip(at_ms: i64, tz: &str) -> (String, Option<String>) { match CORE_OPS.get() { Some(c) => (c.instant_zone_tooltip)(at_ms, tz), None => (String::new(), None) } }
pub(crate) fn relative_time(at_ms: i64, now_ms: i64) -> String { match CORE_OPS.get() { Some(c) => (c.relative_time)(at_ms, now_ms), None => String::new() } }
pub(crate) fn edit_open(s: &mut dyn AutomationsHost, entry: &Entry) { if let Some(c) = CORE_OPS.get() { (c.edit_open)(s, entry); } }
pub(crate) fn cancel_delete(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool { match CORE_OPS.get() { Some(c) => (c.cancel_delete)(s, tx), None => false } }
pub(crate) fn wire_entry_button(btn: Button, target: &Rc<Entry>, action: EntryAction, run: EntryActionFn) -> Button {
    match CORE_OPS.get() { Some(c) => (c.wire_entry_button)(btn, target, action, run), None => btn }
}
pub(crate) fn ask_delete(s: &mut dyn AutomationsHost, key: String, server: ServerKey, id: String, name: String) {
    if let Some(c) = CORE_OPS.get() { (c.ask_delete)(s, key, server, id, name); }
}
pub(crate) fn confirm_delete(s: &mut dyn AutomationsHost, key: &str, server: &ServerKey, id: &str, tx: &mut Tx) {
    if let Some(c) = CORE_OPS.get() { (c.confirm_delete)(s, key, server, id, tx); }
}
pub(crate) fn run_mutate(s: &mut dyn AutomationsHost, entry: &Entry, op: Operation, tx: &mut Tx) {
    if let Some(c) = CORE_OPS.get() { (c.mutate)(s, entry, op, tx); }
}

/// Registers host callbacks used to schedule chunk loads, reload after a stale build, and reset
/// after dismissing a pending delete modal.
pub fn register_host(wake: fn(), reload: ReloadHook, cancel_delete: CancelDeleteHook) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
    HOST_CANCEL_DELETE.set(Some(cancel_delete));
}

/// Updates the mirrored loader phase and invalidates subscribed views on change.
pub fn set_state(next: LoadState) {
    let cur = STATE.get();
    if cur == next || cur == LoadState::Ready { return; }
    STATE.set(next);
    touch_ready();
}

pub fn load_state() -> LoadState { STATE.get() }
pub fn is_ready() -> bool { HOOKS.get().is_some() }
pub fn has_demand() -> bool { INSPECTOR_DEMAND.get() || DELETE_DEMAND.get() }
pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn needs_reset() -> bool { NEEDS_RESET.get() }
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
pub fn take_driver_reset() -> bool { NEEDS_RESET.replace(false) }
pub fn needs_poll() -> bool { !is_ready() && (has_demand() || has_request() || needs_reset() || STATE.get() == LoadState::Loading) }
pub fn reset_on_close() { cancel_pending(); }

/// Cancels all pending inspector/delete demand and resets non-terminal loader state
/// (preserving `Ready` and stale-build state). Returns `true` when active demand was cleared.
pub fn cancel_pending() -> bool {
    let had_inspector = INSPECTOR_DEMAND.replace(false);
    let had_delete = DELETE_DEMAND.replace(false);
    clear_and_maybe_reset(true);
    had_inspector || had_delete
}

/// Installs the live `InspectorHooks` table (idempotent) for host `H` without binding `AutomationsHost`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    INSPECTOR_DEMAND.set(false);
    DELETE_DEMAND.set(false);
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    NEEDS_RESET.set(false);
    set_state(LoadState::Ready);
}

#[inline]
pub(crate) fn note_inspector_hidden() {
    if !is_ready() && INSPECTOR_DEMAND.replace(false) && !has_demand() {
        clear_and_maybe_reset(false);
        if NEEDS_RESET.get() { wake_host(); }
    }
}

#[inline]
fn clear_delete_demand(notify: bool) {
    if !is_ready() && DELETE_DEMAND.replace(false) && !has_demand() {
        clear_and_maybe_reset(notify);
        if NEEDS_RESET.get() { wake_host(); }
    }
}

#[inline]
pub(crate) fn note_delete_closed() { clear_delete_demand(true); }

pub(crate) fn inspector<H: AutomationsHost + 'static>(s: &H, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
    if let Some(hooks) = HOOKS.get() { return (hooks.inspector)(s, p, entry, multi_project, width); }
    subscribe_ready();
    if !<H as AutomationsHost>::is_automations_open(s) {
        note_inspector_hidden();
        return fallback_inspector::<H>(p, STATE.get());
    }
    INSPECTOR_DEMAND.set(true);
    request_load_idle();
    fallback_inspector::<H>(p, STATE.get())
}

pub(crate) fn delete_dialog_view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() { return (hooks.delete_dialog)(s, p, cx); }
    subscribe_ready();
    if !delete_modal_open(s) || !<H as AutomationsHost>::is_automations_open(s) {
        clear_delete_demand(false);
        return Vec::new();
    }
    DELETE_DEMAND.set(true);
    request_load_idle();
    fallback_delete_modal(s, p, cx, STATE.get())
}

fn dismiss_delete_from_view<H: AutomationsHost + 'static>(s: &mut H, tx: &mut Tx) {
    crate::cancel_delete(s, tx);
    tx.animated();
    if HOOKS.get().is_none() && let Some(cancel) = HOST_CANCEL_DELETE.get() { cancel(s, tx); }
}

fn retry_or_reload(stale: bool, host: &mut dyn Any) {
    if stale {
        if let Some(reload) = HOST_RELOAD.get() { reload(host); }
        return;
    }
    if arm_retry() { wake_host(); }
}

fn failure_action_label(stale: bool) -> &'static str {
    if stale { t!("rune.plugins.reload") } else { t!("common.retry") }
}

fn loading_status_row(p: &Pal, k: &Kit) -> El {
    row().role("status").gap(8.0).center_y()
        .child(Loader::new().size(14.0).build(k))
        .child(text(t!("common.loading")).font(BODY).color(p.muted))
}

fn fallback_inspector<H: AutomationsHost + 'static>(p: &Pal, state: LoadState) -> El {
    let k = &kit(p);
    let content = match state {
        LoadState::Failed { stale } => {
            let action_key = if stale { "auto-inspector-split-reload" } else { "auto-inspector-split-retry" };
            let action = button(failure_action_label(stale), ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if !stale { INSPECTOR_DEMAND.set(true); }
                    retry_or_reload(stale, s);
                    if !stale { <H as AutomationsHost>::touch_automations(s); }
                })
                .build(k).key(action_key);
            col().key("auto-inspector-split-failed").items_center().gap(10.0)
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap())
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => loading_status_row(p, k).key("auto-inspector-split-loading"),
    };
    col().key("auto-detail-article").role("article").grow(1.0).shrink().min_w(0.0).min_h(0.0).center().padding(18.0).child(content)
}

fn fallback_delete_modal<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>, state: LoadState) -> Vec<El> {
    let title = t!("automations.delete.title");
    let k = &kit(p);
    let (body, footer) = match state {
        LoadState::Failed { stale } => {
            let body = col().key("auto-delete-split-failed").w_full().padding(16.0).gap(4.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap().w_full());
            let close_btn = button(t!("common.close"), ButtonVariant::Ghost)
                .on_press(dismiss_delete_from_view::<H>).build(k).key("auto-delete-cancel");
            let action_key = if stale { "auto-delete-split-reload" } else { "auto-delete-split-retry" };
            let primary = button(failure_action_label(stale), ButtonVariant::Contrast)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if !stale { DELETE_DEMAND.set(true); }
                    retry_or_reload(stale, s);
                    if !stale { <H as AutomationsHost>::touch_automations(s); }
                })
                .build(k).key(action_key).autofocus();
            let footer = row().key("auto-delete-footer").w_full().padding(16.0).gap(8.0)
                .child(spacer()).child(close_btn).child(primary);
            (body, footer)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            let body = col().key("auto-delete-split-loading").w_full().padding(16.0).gap(10.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(loading_status_row(p, k));
            let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
                .on_press(dismiss_delete_from_view::<H>).build(k).key("auto-delete-cancel").autofocus();
            let footer = row().key("auto-delete-footer").w_full().padding(16.0).gap(8.0)
                .child(spacer()).child(cancel);
            (body, footer)
        }
    };
    let card = dialog_card(p, DialogKind::Form)
        .key("auto-delete-card").role("dialog").label_static(title)
        .modal_tx(true, dismiss_delete_from_view::<H>)
        .child(body).child(footer);
    sized_modal("auto-delete-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, <H as opencode_kernel::AppEnv>::zoom(s)), card)
}

/// Core submodule bindings reachable exclusively through [`build_core_ops`].
mod core_cold {
    use std::any::Any;
    use std::rc::Rc;

    use opencode_kit::servers::ServerKey;
    use opencode_ui::palette::Pal;
    use rune::{El, TextStyle, Tx};
    use rune_kit::Button;

    use super::{EntryActionFn, InspectorCoreOps};
    use crate::detail::EntryAction;
    use crate::parts::{self, Section};
    use crate::source::{self, Entry};
    use crate::{AutomationsHost, edit, format, list};

    fn as_host_impl<H: AutomationsHost + 'static>(host: &dyn Any) -> Option<&dyn AutomationsHost> {
        host.downcast_ref::<H>().map(|s| s as &dyn AutomationsHost)
    }
    fn as_host_mut_impl<H: AutomationsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn AutomationsHost> {
        host.downcast_mut::<H>().map(|s| s as &mut dyn AutomationsHost)
    }
    fn find_entry_impl(s: &dyn AutomationsHost, key: &str, server: &ServerKey, id: &str) -> Option<Rc<Entry>> {
        source::entries(s).iter().find(|e| e.key == key && e.server == *server && e.row.id == id).map(Rc::clone)
    }
    fn entry_action_body_impl(entry: &Entry) -> Rc<str> { entry.action_body() }
    fn session_link_impl<H: AutomationsHost + 'static>(p: &Pal, key: &str, server: ServerKey, id: &str, title: String, font: TextStyle) -> El {
        parts::session_link::<H>(p, key, server, id, title, font)
    }
    fn copy_path_button_impl<H: AutomationsHost + 'static>(host: &dyn Any, p: &Pal, id: &str, shown: String, full_path: String) -> El {
        match host.downcast_ref::<H>() { Some(s) => parts::copy_path_button(s, p, id, shown, full_path), None => rune::el() }
    }
    fn render_section_impl<H: AutomationsHost + 'static>(section: Section, host: &dyn Any, p: &Pal, id: &str) -> El {
        match host.downcast_ref::<H>() { Some(s) => section.render(s, p, id), None => rune::el() }
    }
    fn wire_entry_button_impl<H: AutomationsHost + 'static>(btn: Button, target: &Rc<Entry>, action: EntryAction, run: EntryActionFn) -> Button {
        let target = Rc::clone(target);
        btn.on_press(move |s: &mut H, tx: &mut Tx| run(s, &target, action, tx))
    }

    pub(super) fn build<H: AutomationsHost + 'static>() -> InspectorCoreOps {
        InspectorCoreOps {
            as_host: as_host_impl::<H>,
            as_host_mut: as_host_mut_impl::<H>,
            find_entry: find_entry_impl,
            is_running: source::is_running,
            action_icon: list::action_icon,
            entry_action_body: entry_action_body_impl,
            rule: parts::rule,
            selectable_text: parts::selectable_text,
            session_link: session_link_impl::<H>,
            copy_path_button: copy_path_button_impl::<H>,
            render_section: render_section_impl::<H>,
            at_trigger_instant: format::at_trigger_instant,
            format_date: format::format_date,
            instant_zone_tooltip: format::instant_zone_tooltip,
            relative_time: format::relative_time,
            edit_open: edit::open,
            cancel_delete: crate::cancel_delete,
            wire_entry_button: wire_entry_button_impl::<H>,
            ask_delete: crate::ask_delete,
            confirm_delete: crate::confirm_delete,
            mutate: source::mutate,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
///
/// Every entry point bounds `H: 'static` only so `automations_inspector` never emits
/// `<H as AutomationsHost>` vtable relocations into shared modules.
mod cold {
    use std::any::Any;
    use std::rc::Rc;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El};

    use super::InspectorHooks;
    use crate::source::Entry;
    use crate::{delete_dialog, detail};

    fn inspector_hook<H: 'static>(host: &dyn Any, p: &Pal, entry: &Rc<Entry>, multi_project: bool, width: f32) -> El {
        detail::inspector_any::<H>(host, p, entry, multi_project, width)
    }
    fn delete_dialog_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let Some(cx) = cx.downcast_ref::<Cx<H>>() else { return Vec::new(); };
        delete_dialog::view_any::<H>(host, p, cx)
    }

    pub(super) fn build<H: 'static>() -> InspectorHooks {
        InspectorHooks { inspector: inspector_hook::<H>, delete_dialog: delete_dialog_hook::<H> }
    }
}
