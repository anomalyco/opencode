//! Safe function-pointer hook tables, load-state tracking, and unloaded fallbacks for the lazy
//! `automations_edit` (`dialog`, `schedule`, `schedule_view`, and edit save state machine) and
//! `automations_once` (`DateTimeField` / `TimeField` controls and calendar popover) WebAssembly
//! chunks, plus the `automations`-owned `CoreOps` vtable.
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-automations` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_core_for`] inside `automations` initialization (and before
//! Frame 0 on unsplit web builds), [`install_for`] from `automations_edit`, and
//! [`install_picker_for`] from `automations_once` (first rendered on `Once | Daily | ends_on`).

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::thread::LocalKey;

use opencode_i18n::t;
use opencode_kit::model::{AutomationInfo, AutomationTrigger, AutomationUpdate};
use opencode_kit::servers::ServerKey;
use opencode_ui::dialog::TITLE;
use opencode_ui::palette::{Pal, kit};
use opencode_ui::widgets::{
    BODY, DialogKind, DialogSize, Fit, button, dialog_card, dialog_window, sized_modal,
};
use rune::{Cx, El, Tracked, Tx, col, row, spacer, text};
use rune_kit::{ButtonVariant, ControlSize, DateTimeFieldState, Kit, Loader, TimeFieldState};

use super::Event;
use super::schedule_view::{DateTimeFieldSpec, DateTimeSlot, EditPickerAccess};
use crate::source::{Entry, ProbeToken};
use crate::{AutomationsHost, State};

/// Load lifecycle mirrored from `opencode-desktop`'s `automations_edit` and `automations_once`
/// split drivers.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState {
    #[default]
    Idle,
    Loading,
    Ready,
    Failed { stale: bool },
}

/// Narrow mutable slot accessor implemented by `opencode-desktop`'s `App` for `automations_once`
/// so `DateTimeField::on_edit` / `TimeField::on_edit` bind without referencing `AutomationsHost`.
pub trait AutomationsStateMut: 'static {
    fn automations_state_mut(&mut self) -> &mut State;
}

struct PendingOpen {
    server: ServerKey,
    id: String,
    fixture_mode: bool,
}

type ViewHook = fn(&dyn Any, &Pal, &dyn Any) -> Vec<El>;
type OpenHook = fn(&mut dyn AutomationsHost, &Entry);
type DispatchHook = fn(&mut dyn AutomationsHost, Event, &mut Tx);
type CloseHook = fn(&mut dyn AutomationsHost, &mut Tx) -> bool;
type ReloadHook = fn(&mut dyn Any);
type CancelHook = fn(&mut dyn Any, &mut Tx);

type FindEntryFn = fn(&dyn AutomationsHost, &ServerKey, &str) -> Option<Rc<Entry>>;
type SendEditFn = fn(&mut dyn AutomationsHost, &ServerKey, String, AutomationUpdate, ProbeToken) -> bool;
type ApplyEditFn = fn(&mut dyn AutomationsHost, &ServerKey, &str, Option<Box<AutomationInfo>>);
type CloneRowFn = fn(&dyn AutomationsHost, &ServerKey, &str) -> Option<AutomationInfo>;
type DateTimeHook = fn(&Kit, &DateTimeFieldState, DateTimeFieldSpec, EditPickerAccess, &mut Vec<El>) -> El;
type TimeHook = fn(&Kit, &TimeFieldState, bool, EditPickerAccess) -> El;

/// `automations`-owned edit-mutation callbacks registered via `MutatePhase::edit_core_ops`.
#[derive(Clone, Copy)]
pub(crate) struct MutateOps {
    pub(crate) send_edit: SendEditFn,
    pub(crate) apply_edit: ApplyEditFn,
    pub(crate) clone_row: CloneRowFn,
}

#[derive(Clone, Copy)]
struct CoreOps {
    as_host: fn(&dyn Any) -> Option<&dyn AutomationsHost>,
    as_host_mut: fn(&mut dyn Any) -> Option<&mut dyn AutomationsHost>,
    replay_pending: fn(&mut dyn Any) -> bool,
    find_entry: FindEntryFn,
    mutate: MutateOps,
    relative_time: fn(i64, i64) -> String,
    local_tz_name: fn() -> Option<&'static str>,
    at_trigger_instant: fn(&AutomationInfo) -> Option<i64>,
    parse_iso_instant: fn(&str, &str) -> Option<i64>,
    parse_cron_field: fn(&str, u32, u32, bool) -> Option<Vec<u32>>,
    instant_input: fn(i64) -> String,
    pending_trigger_label: fn(&AutomationTrigger) -> String,
}

#[derive(Clone, Copy)]
struct EditHooks {
    view: ViewHook,
    open: OpenHook,
    dispatch: DispatchHook,
    close: CloseHook,
}

#[derive(Clone, Copy)]
struct PickerHooks {
    date_time: DateTimeHook,
    time: TimeHook,
}

#[derive(Clone, Copy)]
struct PickerKeys {
    loading: &'static str,
    failed: &'static str,
    retry: &'static str,
    reload: &'static str,
}

const ONCE_KEYS: PickerKeys = PickerKeys { loading: "auto-edit-once-loading", failed: "auto-edit-once-failed", retry: "auto-edit-once-retry", reload: "auto-edit-once-reload" };
const ENDS_KEYS: PickerKeys = PickerKeys { loading: "auto-edit-ends-loading", failed: "auto-edit-ends-failed", retry: "auto-edit-ends-retry", reload: "auto-edit-ends-reload" };
const AT_KEYS: PickerKeys = PickerKeys { loading: "auto-edit-at-loading", failed: "auto-edit-at-failed", retry: "auto-edit-at-retry", reload: "auto-edit-at-reload" };

struct LoadChannel {
    ready: Tracked<()>,
    state: Cell<LoadState>,
    wake: Cell<Option<fn()>>,
    reload: Cell<Option<ReloadHook>>,
    load_req: Cell<bool>,
    retry_req: Cell<bool>,
    needs_reset: Cell<bool>,
}

impl LoadChannel {
    fn new() -> Self {
        Self {
            ready: Tracked::new(()),
            state: Cell::new(LoadState::Idle),
            wake: Cell::new(None),
            reload: Cell::new(None),
            load_req: Cell::new(false),
            retry_req: Cell::new(false),
            needs_reset: Cell::new(false),
        }
    }

    fn touch(&self) { Tracked::touch(&self.ready); }
    fn subscribe(&self) { Tracked::token(&self.ready).record(); }
    fn has_request(&self) -> bool { self.load_req.get() || self.retry_req.get() }
    fn take_requests(&self) -> (bool, bool) { (self.load_req.replace(false), self.retry_req.replace(false)) }

    fn set_state(&self, next: LoadState) {
        let cur = self.state.get();
        if cur == next || cur == LoadState::Ready {
            return;
        }
        self.state.set(next);
        self.touch();
    }

    fn clear_and_maybe_reset(&self, notify: bool) {
        let cleared_load = self.load_req.replace(false);
        let cleared_retry = self.retry_req.replace(false);
        let cur = self.state.get();
        let should_reset = matches!(cur, LoadState::Loading | LoadState::Failed { stale: false })
            || ((cleared_load || cleared_retry) && cur == LoadState::Idle);
        if should_reset {
            self.state.set(LoadState::Idle);
            self.needs_reset.set(true);
            if notify {
                self.touch();
            }
        }
    }

    fn arm_retry(&self) -> bool {
        if !matches!(self.state.get(), LoadState::Failed { stale: false }) {
            return false;
        }
        let prev_retry = self.retry_req.replace(true);
        let prev_load = self.load_req.replace(true);
        !prev_retry || !prev_load
    }

    fn mark_ready(&self) {
        self.load_req.set(false);
        self.retry_req.set(false);
        self.needs_reset.set(false);
        self.set_state(LoadState::Ready);
    }
}

thread_local! {
    static CORE_OPS: Cell<Option<CoreOps>> = const { Cell::new(None) };
    static HOOKS: Cell<Option<EditHooks>> = const { Cell::new(None) };
    static EDIT: LoadChannel = LoadChannel::new();
    static HOST_CANCEL: Cell<Option<CancelHook>> = const { Cell::new(None) };
    static PENDING: RefCell<Option<PendingOpen>> = const { RefCell::new(None) };
    static PICKER_HOOKS: Cell<Option<PickerHooks>> = const { Cell::new(None) };
    static PICKER: LoadChannel = LoadChannel::new();
    static PICKER_DEMAND: Cell<bool> = const { Cell::new(false) };
    static PICKER_SEEN: Cell<bool> = const { Cell::new(false) };
    static PICKER_RENDER_VISIBLE: Cell<bool> = const { Cell::new(false) };
}

fn wake_channel(ch: &'static LocalKey<LoadChannel>) {
    if let Some(wake) = ch.with(|c| c.wake.get()) {
        wake();
    }
}

/// Registers the `automations`-owned `CoreOps` table (idempotent) for host `H` so
/// `automations_edit` and `automations_once` never hold direct edges into `source::entries`,
/// `source::mutate`, shared `format` helpers, or `<H as AutomationsHost>` vtables.
#[inline(never)]
pub fn install_core_for<H: AutomationsHost + 'static>() {
    if CORE_OPS.get().is_none() {
        CORE_OPS.set(Some(core_cold::build::<H>()));
    }
}

pub(super) fn as_host(host: &dyn Any) -> Option<&dyn AutomationsHost> { CORE_OPS.get().and_then(|c| (c.as_host)(host)) }
fn as_host_mut(host: &mut dyn Any) -> Option<&mut dyn AutomationsHost> { CORE_OPS.get().and_then(|c| (c.as_host_mut)(host)) }
pub(super) fn state_mut(host: &mut dyn Any) -> Option<&mut State> { Some(as_host_mut(host)?.automations_mut()) }
pub(super) fn with_host_mut(host: &mut dyn Any, f: impl FnOnce(&mut dyn AutomationsHost)) {
    if let Some(h) = as_host_mut(host) { f(h); }
}
pub(crate) fn send_edit(s: &mut dyn AutomationsHost, server: &ServerKey, id: String, update: AutomationUpdate, token: ProbeToken) -> bool {
    CORE_OPS.get().is_some_and(|c| (c.mutate.send_edit)(s, server, id, update, token))
}
pub(crate) fn apply_edit(s: &mut dyn AutomationsHost, server: &ServerKey, id: &str, row: Option<Box<AutomationInfo>>) {
    if let Some(c) = CORE_OPS.get() { (c.mutate.apply_edit)(s, server, id, row); }
}
pub(crate) fn clone_row(s: &dyn AutomationsHost, server: &ServerKey, id: &str) -> Option<AutomationInfo> { CORE_OPS.get().and_then(|c| (c.mutate.clone_row)(s, server, id)) }
pub(super) fn local_tz_name() -> Option<&'static str> { CORE_OPS.get().and_then(|c| (c.local_tz_name)()) }
pub(super) fn at_trigger_instant(row: &AutomationInfo) -> Option<i64> { CORE_OPS.get().and_then(|c| (c.at_trigger_instant)(row)) }
pub(crate) fn parse_iso_instant(s: &str, tz: &str) -> Option<i64> { CORE_OPS.get().and_then(|c| (c.parse_iso_instant)(s, tz)) }
pub(super) fn parse_cron_field(raw: &str, min: u32, max: u32, dow: bool) -> Option<Vec<u32>> { CORE_OPS.get().and_then(|c| (c.parse_cron_field)(raw, min, max, dow)) }
pub(super) fn relative_time(at_ms: i64, now_ms: i64) -> String {
    match CORE_OPS.get() { Some(c) => (c.relative_time)(at_ms, now_ms), None => String::new() }
}
pub(super) fn instant_input(at_ms: i64) -> String {
    match CORE_OPS.get() { Some(c) => (c.instant_input)(at_ms), None => String::new() }
}
pub(super) fn pending_trigger_label(trigger: &AutomationTrigger) -> String {
    match CORE_OPS.get() { Some(c) => (c.pending_trigger_label)(trigger), None => String::new() }
}

/// Registers host callbacks used to schedule chunk loads, reload after a stale build, or cancel
/// and reset the split driver when the unloaded fallback modal is dismissed.
pub fn register_host(wake: fn(), reload: ReloadHook, cancel: CancelHook) {
    EDIT.with(|c| {
        c.wake.set(Some(wake));
        c.reload.set(Some(reload));
    });
    HOST_CANCEL.set(Some(cancel));
}

/// Updates the mirrored loader phase and invalidates subscribed overlay views on change.
pub fn set_state(next: LoadState) { EDIT.with(|c| c.set_state(next)); }
pub fn load_state() -> LoadState { EDIT.with(|c| c.state.get()) }
pub fn is_ready() -> bool { HOOKS.get().is_some() }
pub fn is_pending_open() -> bool { PENDING.with(|cell| cell.borrow().is_some()) }
pub fn has_request() -> bool { EDIT.with(LoadChannel::has_request) }
pub fn take_requests() -> (bool, bool) { EDIT.with(LoadChannel::take_requests) }
pub fn take_driver_reset() -> bool { EDIT.with(|c| c.needs_reset.replace(false)) }

/// Drops any buffered edit target without altering loader state.
pub fn clear_pending() -> bool {
    let had = PENDING.with(|cell| cell.borrow_mut().take().is_some());
    if had {
        EDIT.with(LoadChannel::touch);
    }
    had
}

/// Cancels any pending edit open and resets non-terminal loader state so the next open starts with
/// a fresh `SplitSlot` deadline. Returns `true` when a pending modal was cleared.
pub fn cancel_pending() -> bool {
    let had = clear_pending();
    EDIT.with(|c| c.clear_and_maybe_reset(true));
    had
}

/// Cancels a pending edit open if its target server satisfies `matches_server`.
pub fn cancel_matching_server(matches_server: impl FnOnce(&ServerKey) -> bool) -> bool {
    let matched = PENDING.with(|cell| {
        cell.borrow().as_ref().is_some_and(|pending| matches_server(&pending.server))
    });
    if matched {
        return cancel_pending();
    }
    false
}

/// Clears pending edit state when the host closes before the chunk settles.
pub fn reset_on_close() { cancel_pending(); }

/// Installs the live `EditHooks` table (idempotent) for host `H` without binding `AutomationsHost`.
#[inline(never)]
pub fn install_for<H: 'static>() {
    if HOOKS.get().is_none() {
        HOOKS.set(Some(cold::build::<H>()));
    }
    EDIT.with(LoadChannel::mark_ready);
}

fn replay_pending_with(s: &mut dyn AutomationsHost, find_entry: FindEntryFn) -> bool {
    let Some(pending) = PENDING.with(|cell| cell.borrow_mut().take()) else {
        return false;
    };
    EDIT.with(LoadChannel::touch);
    let Some(hooks) = HOOKS.get() else {
        return false;
    };
    if s.automations_untracked().fixture_mode != pending.fixture_mode {
        return false;
    }
    let Some(entry) = find_entry(s, &pending.server, &pending.id) else {
        return false;
    };
    (hooks.open)(s, &entry);
    true
}

/// Opens the buffered edit target if it still exists on its originating server and fixture mode;
/// otherwise discards it.
pub fn replay_pending(s: &mut dyn AutomationsHost) -> bool {
    let Some(core) = CORE_OPS.get() else {
        clear_pending();
        return false;
    };
    replay_pending_with(s, core.find_entry)
}

/// Type-erased [`replay_pending`] used by `automations_edit` so it never unsizes `App` to
/// `&mut dyn AutomationsHost` or references `source::entries` directly.
pub fn replay_pending_host(host: &mut dyn Any) -> bool {
    let Some(core) = CORE_OPS.get() else {
        clear_pending();
        return false;
    };
    (core.replay_pending)(host)
}

pub(super) fn open(s: &mut dyn AutomationsHost, entry: &Entry) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.open)(s, entry);
        return;
    }
    let pending = PendingOpen {
        server: entry.server.clone(),
        id: entry.row.id.clone(),
        fixture_mode: s.automations_untracked().fixture_mode,
    };
    PENDING.with(|cell| *cell.borrow_mut() = Some(pending));
    let should_wake = EDIT.with(|c| match c.state.get() {
        LoadState::Idle => !c.load_req.replace(true),
        LoadState::Failed { stale: false } => c.arm_retry(),
        LoadState::Loading | LoadState::Failed { stale: true } | LoadState::Ready => false,
    });
    if should_wake {
        wake_channel(&EDIT);
    }
    EDIT.with(LoadChannel::touch);
    s.touch_automations();
}

pub(super) fn close(s: &mut dyn AutomationsHost, tx: &mut Tx) -> bool {
    if let Some(hooks) = HOOKS.get() {
        let closed = (hooks.close)(s, tx);
        if closed && !is_picker_ready() {
            cancel_picker_pending();
            if picker_needs_reset() {
                wake_channel(&PICKER);
            }
        }
        return closed;
    }
    let had = cancel_pending();
    if had {
        s.touch_automations();
        tx.animated();
        if EDIT.with(|c| c.needs_reset.get()) {
            wake_channel(&EDIT);
        }
    }
    had
}

pub(super) fn dispatch(s: &mut dyn AutomationsHost, event: Event, tx: &mut Tx) {
    if let Some(hooks) = HOOKS.get() {
        (hooks.dispatch)(s, event, tx);
        return;
    }
    if matches!(event, Event::Close | Event::Dismiss) {
        close(s, tx);
    }
}

pub(super) fn view<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>) -> Vec<El> {
    if let Some(hooks) = HOOKS.get() {
        return (hooks.view)(s, p, cx);
    }
    EDIT.with(LoadChannel::subscribe);
    if !is_pending_open() || !s.is_automations_open() {
        return Vec::new();
    }
    fallback_modal(s, p, cx, load_state())
}

fn dismiss_from_view<H: AutomationsHost + 'static>(s: &mut H, tx: &mut Tx) {
    if HOOKS.get().is_none()
        && let Some(cancel) = HOST_CANCEL.get()
    {
        cancel(s, tx);
        return;
    }
    close(s, tx);
}

fn retry_or_reload(ch: &'static LocalKey<LoadChannel>, stale: bool, host: &mut dyn Any) {
    if stale {
        if let Some(reload) = ch.with(|c| c.reload.get()) { reload(host); }
        return;
    }
    if ch.with(LoadChannel::arm_retry) { wake_channel(ch); }
}

fn failure_action_label(stale: bool) -> &'static str {
    if stale { t!("rune.plugins.reload") } else { t!("common.retry") }
}

fn loading_status_row(p: &Pal, k: &Kit) -> El {
    row().role("status").gap(8.0).center_y()
        .child(Loader::new().size(14.0).build(k))
        .child(text(t!("common.loading")).font(BODY).color(p.muted))
}

fn fallback_modal<H: AutomationsHost + 'static>(s: &H, p: &Pal, cx: &Cx<H>, state: LoadState) -> Vec<El> {
    let title = t!("rune.automations.edit.title");
    let k = &kit(p);
    let (body, footer) = match state {
        LoadState::Failed { stale } => {
            let body = col().key("auto-edit-split-failed").w_full().padding(16.0).gap(4.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(text(t!("common.requestFailed")).role("alert").font(BODY).color(p.muted).wrap().w_full());
            let close_btn = button(t!("common.close"), ButtonVariant::Ghost)
                .on_press(dismiss_from_view::<H>).build(k).key("auto-edit-cancel");
            let action_key = if stale { "auto-edit-split-reload" } else { "auto-edit-split-retry" };
            let primary = button(failure_action_label(stale), ButtonVariant::Contrast)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    retry_or_reload(&EDIT, stale, s);
                    if !stale { s.touch_automations(); }
                })
                .build(k).key(action_key).autofocus();
            let footer = row().key("auto-edit-footer").w_full().padding(16.0).gap(8.0)
                .child(spacer()).child(close_btn).child(primary);
            (body, footer)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            let body = col().key("auto-edit-split-loading").w_full().padding(16.0).gap(10.0)
                .child(text(title).font(TITLE).color(p.text))
                .child(loading_status_row(p, k));
            let cancel = button(t!("common.cancel"), ButtonVariant::Ghost)
                .on_press(dismiss_from_view::<H>).build(k).key("auto-edit-cancel").autofocus();
            let footer = row().key("auto-edit-footer").w_full().padding(16.0).gap(8.0)
                .child(spacer()).child(cancel);
            (body, footer)
        }
    };
    let card = dialog_card(p, DialogKind::Form)
        .key("auto-edit-card")
        .role("dialog")
        .label_static(title)
        .modal_tx(true, dismiss_from_view::<H>)
        .child(body)
        .child(footer);
    sized_modal("auto-edit-dialog", p, DialogSize::Normal, Fit::Content, dialog_window(cx, s.zoom()), card)
}

/// Registers host callbacks for the lazy `automations_once` date/time picker chunk.
pub fn register_picker_host(wake: fn(), reload: ReloadHook) {
    PICKER.with(|c| {
        c.wake.set(Some(wake));
        c.reload.set(Some(reload));
    });
}

/// Updates the mirrored `automations_once` loader phase and invalidates subscribed views on change.
pub fn set_picker_state(next: LoadState) { PICKER.with(|c| c.set_state(next)); }
pub fn picker_load_state() -> LoadState { PICKER.with(|c| c.state.get()) }
pub fn is_picker_ready() -> bool { PICKER_HOOKS.get().is_some() }
pub fn has_picker_demand() -> bool { PICKER_DEMAND.get() }
pub fn has_picker_request() -> bool { PICKER.with(LoadChannel::has_request) }
pub fn picker_needs_reset() -> bool { PICKER.with(|c| c.needs_reset.get()) }
pub fn take_picker_requests() -> (bool, bool) { PICKER.with(LoadChannel::take_requests) }
pub fn take_picker_driver_reset() -> bool { PICKER.with(|c| c.needs_reset.replace(false)) }

pub fn picker_needs_poll() -> bool {
    !is_picker_ready()
        && (has_picker_demand()
            || has_picker_request()
            || picker_needs_reset()
            || picker_load_state() == LoadState::Loading)
}

fn cancel_picker_pending_inner(notify: bool) -> bool {
    let had = PICKER_DEMAND.replace(false);
    PICKER_SEEN.set(false);
    PICKER_RENDER_VISIBLE.set(false);
    PICKER.with(|c| c.clear_and_maybe_reset(notify));
    had
}

/// Cancels any pending picker load and resets non-terminal loader state (preserving `Ready` and
/// stale-build state). Returns `true` when active picker demand was cleared.
pub fn cancel_picker_pending() -> bool { cancel_picker_pending_inner(true) }

/// Clears pending picker state when the host closes before the chunk settles.
pub fn reset_picker_on_close() { cancel_picker_pending(); }

/// Installs the live `PickerHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_picker_for<H: AutomationsStateMut>() {
    if PICKER_HOOKS.get().is_none() {
        PICKER_HOOKS.set(Some(picker_cold::build::<H>()));
    }
    PICKER_DEMAND.set(false);
    PICKER_SEEN.set(false);
    PICKER_RENDER_VISIBLE.set(false);
    PICKER.with(LoadChannel::mark_ready);
}

pub(super) fn begin_picker_render() {
    if !is_picker_ready() {
        PICKER_RENDER_VISIBLE.set(true);
        PICKER_SEEN.set(false);
    }
}

pub(super) fn clear_picker_demand_silent() {
    PICKER_RENDER_VISIBLE.set(false);
    if is_picker_ready() {
        return;
    }
    let had = cancel_picker_pending_inner(false);
    if had || picker_needs_reset() {
        wake_channel(&PICKER);
    }
}

pub(super) fn end_picker_render() {
    PICKER_RENDER_VISIBLE.set(false);
    if !PICKER_SEEN.get() {
        clear_picker_demand_silent();
    }
}

fn note_picker_needed() {
    PICKER.with(LoadChannel::subscribe);
    if !PICKER_RENDER_VISIBLE.get() {
        return;
    }
    PICKER_SEEN.set(true);
    PICKER_DEMAND.set(true);
    let should_wake = PICKER.with(|c| c.state.get() == LoadState::Idle && !c.load_req.replace(true));
    if should_wake {
        wake_channel(&PICKER);
    }
}

pub(super) fn date_time_field<H: 'static>(
    p: &Pal,
    k: &Kit,
    state: &DateTimeFieldState,
    spec: DateTimeFieldSpec,
    access: EditPickerAccess,
    layer: &mut Vec<El>,
) -> El {
    if let Some(hooks) = PICKER_HOOKS.get() {
        return (hooks.date_time)(k, state, spec, access, layer);
    }
    note_picker_needed();
    let keys = match spec.slot {
        DateTimeSlot::Once => &ONCE_KEYS,
        DateTimeSlot::Ends => &ENDS_KEYS,
    };
    fallback_picker::<H>(p, k, keys, spec.label, 260.0)
}

pub(super) fn time_field<H: 'static>(
    p: &Pal,
    k: &Kit,
    state: &TimeFieldState,
    saving: bool,
    access: EditPickerAccess,
) -> El {
    if let Some(hooks) = PICKER_HOOKS.get() {
        return (hooks.time)(k, state, saving, access);
    }
    note_picker_needed();
    fallback_picker::<H>(p, k, &AT_KEYS, t!("rune.automations.edit.time"), 140.0)
}

fn fallback_picker<H: 'static>(p: &Pal, k: &Kit, keys: &PickerKeys, label_text: &'static str, width: f32) -> El {
    let shell = |key| row().key(key).min_w(width).px(10.0).gap(8.0).center_y().radius(6.0).border(0.5, p.border).fill(p.layer2);
    match picker_load_state() {
        LoadState::Failed { stale } => {
            let action_key = if stale { keys.reload } else { keys.retry };
            let action = button(failure_action_label(stale), ButtonVariant::Neutral)
                .control_size(ControlSize::Small)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if !stale { PICKER_DEMAND.set(true); }
                    retry_or_reload(&PICKER, stale, s);
                    if !stale { with_host_mut(s, |h| h.touch_automations()); }
                })
                .build(k).key(action_key);
            shell(keys.failed).role("alert").min_h(32.0).py(4.0)
                .child(text(t!("common.requestFailed")).font(BODY).color(p.muted))
                .child(action)
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => {
            shell(keys.loading).label_static(label_text).h(32.0).child(loading_status_row(p, k))
        }
    }
}

/// Core submodule bindings reachable exclusively through [`install_core_for`].
mod core_cold {
    use std::any::Any;
    use std::rc::Rc;

    use opencode_kit::servers::ServerKey;

    use super::CoreOps;
    use crate::source::{self, Entry, MutatePhase};
    use crate::{AutomationsHost, format};

    fn as_host_impl<H: AutomationsHost + 'static>(host: &dyn Any) -> Option<&dyn AutomationsHost> {
        host.downcast_ref::<H>().map(|s| s as &dyn AutomationsHost)
    }

    fn as_host_mut_impl<H: AutomationsHost + 'static>(host: &mut dyn Any) -> Option<&mut dyn AutomationsHost> {
        host.downcast_mut::<H>().map(|s| s as &mut dyn AutomationsHost)
    }

    fn find_entry_impl(s: &dyn AutomationsHost, server: &ServerKey, id: &str) -> Option<Rc<Entry>> {
        source::entries(s)
            .iter()
            .find(|entry| entry.row.id == id && s.same_peer_key(&entry.server, server))
            .map(Rc::clone)
    }

    fn replay_pending_any<H: AutomationsHost + 'static>(host: &mut dyn Any) -> bool {
        let Some(s) = host.downcast_mut::<H>() else {
            super::clear_pending();
            return false;
        };
        super::replay_pending_with(s, find_entry_impl)
    }

    pub(super) fn build<H: AutomationsHost + 'static>() -> CoreOps {
        CoreOps {
            as_host: as_host_impl::<H>,
            as_host_mut: as_host_mut_impl::<H>,
            replay_pending: replay_pending_any::<H>,
            find_entry: find_entry_impl,
            mutate: MutatePhase::edit_core_ops(),
            relative_time: format::relative_time,
            local_tz_name: format::local_tz_name,
            at_trigger_instant: format::at_trigger_instant,
            parse_iso_instant: format::parse_iso_instant,
            parse_cron_field: format::parse_cron_field,
            instant_input: format::instant_input,
            pending_trigger_label: format::pending_trigger_label,
        }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::{Cx, El, Tx};

    use super::EditHooks;
    use crate::AutomationsHost;
    use crate::edit::{Event, close_impl, dialog, dispatch_impl, open_impl};

    fn view_hook<H: 'static>(host: &dyn Any, p: &Pal, cx: &dyn Any) -> Vec<El> {
        let Some(cx) = cx.downcast_ref::<Cx<H>>() else {
            return Vec::new();
        };
        dialog::view_any::<H>(host, p, cx)
    }

    fn dispatch_hook(s: &mut dyn AutomationsHost, event: Event, tx: &mut Tx) {
        if matches!(event, Event::Submit(_)) && dialog::picker_blocks_submit(s) {
            return;
        }
        dispatch_impl(s, event, tx);
    }

    pub(super) fn build<H: 'static>() -> EditHooks {
        EditHooks { view: view_hook::<H>, open: open_impl, dispatch: dispatch_hook, close: close_impl }
    }
}

/// Cold submodule bindings reachable exclusively through [`install_picker_for`].
mod picker_cold {
    use rune::El;
    use rune_kit::{DateTimeFieldState, Kit, TimeFieldState};

    use super::{AutomationsStateMut, PickerHooks};
    use crate::edit::schedule_view::{self, DateTimeFieldSpec, EditPickerAccess, PickerBind};

    fn bind<H: AutomationsStateMut>(access: EditPickerAccess) -> PickerBind<H> {
        PickerBind { state: H::automations_state_mut, access, with_host: |s, f| super::with_host_mut(s, f) }
    }

    fn date_time_hook<H: AutomationsStateMut>(
        k: &Kit,
        state: &DateTimeFieldState,
        spec: DateTimeFieldSpec,
        access: EditPickerAccess,
        layer: &mut Vec<El>,
    ) -> El {
        schedule_view::build_date_time_field::<H>(k, state, spec, bind::<H>(access), layer)
    }

    fn time_hook<H: AutomationsStateMut>(k: &Kit, state: &TimeFieldState, saving: bool, access: EditPickerAccess) -> El {
        schedule_view::build_time_field::<H>(k, state, saving, bind::<H>(access))
    }

    pub(super) fn build<H: AutomationsStateMut>() -> PickerHooks {
        PickerHooks { date_time: date_time_hook::<H>, time: time_hook::<H> }
    }
}