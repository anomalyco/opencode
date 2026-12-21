//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for lazy
//! `send_failed` WebAssembly loading (`ops`, `outbox`, `receipt`, `row::sent`, `store` reads, and
//! `view`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-inbox` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit `wasm32`
//! builds and exclusively from its lazy `send_failed` loader on split builds.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::rc::Rc;

use opencode_i18n::t;
use opencode_kit::client::Write;
use opencode_kit::model::Message;
use opencode_kit::wire_error::WireError;
use opencode_storage::Storage;
use opencode_ui::focus::FocusExt;
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use opencode_ui::virtual_key::with_prefixed_key;
use rune::{El, Tracked, Tx, row, text};

use super::machine::Event;
use super::{Phase, SendFailedHost, Sent, SlowSend, State};

const MAX_PENDING_DROPS: usize = 256;
const MAX_PENDING_OPS: usize = 64;

/// Buffered cancellation recorded while `send_failed` is unloaded: `(outbox_server, session, id)`.
pub type PendingDrop = (Option<String>, String, String);
/// Buffered delivery settlement while `send_failed` is unloaded: `(outbox_server, id, admitted)`.
pub type PendingSendId = (Option<String>, String, bool);
/// Buffered steer promotion while `send_failed` is unloaded: `(outbox_server, session, id)`.
pub type PendingSteer = (Option<String>, String, String);
/// Buffered queue-first anchor remap while `send_failed` is unloaded: `(outbox_server, session, moved)`.
pub type PendingRemap = (Option<String>, String, Vec<(String, String)>);

/// Load lifecycle mirrored from `opencode-desktop`'s `send_failed` split driver.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum LoadState { #[default] Idle, Loading, Ready, Failed { stale: bool } }

type StrBoolFn = fn(&mut dyn SendFailedHost, &str) -> bool;
type PairBoolFn = fn(&mut dyn SendFailedHost, &str, &str) -> bool;
type PairVoidFn = fn(&mut dyn SendFailedHost, &str, &str);
type EnqueueFn = fn(&mut dyn SendFailedHost, Sent, Write) -> bool;
type RemapFn = fn(&mut dyn SendFailedHost, &str, &[(String, String)]);
type FooterFn = fn(&dyn Any, &Pal, &str) -> Option<El>;

#[derive(Clone, Copy)]
struct SendFailedHooks {
    step_send: fn(&mut dyn SendFailedHost, &str, Event) -> bool,
    send_failed: fn(&mut dyn SendFailedHost, &str, &WireError) -> bool,
    check_sends: fn(&mut dyn SendFailedHost),
    poll_sends: fn(&mut dyn SendFailedHost) -> bool,
    judge_sends_by_page: fn(&mut dyn SendFailedHost, &str, &[Message]) -> bool,
    judge_sends_by_inbox: fn(&mut dyn SendFailedHost, &str, &[String]) -> bool,
    admitted_send: StrBoolFn,
    drop_cancelled: PairBoolFn,
    drop_session: PairBoolFn,
    accept_send: StrBoolFn,
    retry_send: fn(&mut dyn SendFailedHost, &str),
    edit_failed_send: fn(&mut dyn SendFailedHost, &str),
    open_outbox: fn(&mut dyn SendFailedHost),
    listen_outbox: fn(&dyn SendFailedHost),
    show_outbox: fn(&mut dyn SendFailedHost),
    enqueue_prepared: EnqueueFn,
    release_prepared: fn(&mut dyn SendFailedHost, &str, Option<String>),
    enqueue_prompt: EnqueueFn,
    enqueue_prompt_first: EnqueueFn,
    remap_first_after: RemapFn,
    steer_waiting_outbox: PairBoolFn,
    tick_outbox: fn(&mut dyn SendFailedHost, &mut Tx) -> bool,
    pump_outbox: fn(&mut dyn SendFailedHost) -> bool,
    restore_draft: fn(&mut dyn SendFailedHost, Sent),
    retry_restored: fn(&mut dyn SendFailedHost) -> bool,
    outbox_action: PairVoidFn,
    footer: FooterFn,
    footer_version: fn(&dyn SendFailedHost, &str) -> u64,
}

thread_local! {
    static HOOKS: Cell<Option<SendFailedHooks>> = const { Cell::new(None) };
    static READY_GEN: Tracked<()> = Tracked::new(());
    static MEMO_GEN: Rc<Cell<u64>> = Rc::new(Cell::new(0));
    static LOAD_STATE: Cell<LoadState> = const { Cell::new(LoadState::Idle) };
    static HOST_WAKE: Cell<Option<fn()>> = const { Cell::new(None) };
    static HOST_RELOAD: Cell<Option<fn(&mut dyn Any)>> = const { Cell::new(None) };
    static LOAD_REQ: Cell<bool> = const { Cell::new(false) };
    static RETRY_REQ: Cell<bool> = const { Cell::new(false) };
    static DEFERRED_RENDERED: Cell<bool> = const { Cell::new(false) };
    static PENDING_DROPS: RefCell<Vec<PendingDrop>> = const { RefCell::new(Vec::new()) };
    static PENDING_SEND_IDS: RefCell<Vec<PendingSendId>> = const { RefCell::new(Vec::new()) };
    static PENDING_STEERS: RefCell<Vec<PendingSteer>> = const { RefCell::new(Vec::new()) };
    static PENDING_REMAPS: RefCell<Vec<PendingRemap>> = const { RefCell::new(Vec::new()) };
}

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

/// Updates the mirrored loader phase and invalidates subscribed regions on transitions.
pub fn set_state(next: LoadState) {
    let cur = LOAD_STATE.get();
    if cur == next || cur == LoadState::Ready { return; }
    LOAD_STATE.set(next);
    MEMO_GEN.with(|cell| cell.set(cell.get().wrapping_add(1)));
    READY_GEN.with(Tracked::touch);
}

#[inline] pub fn state() -> LoadState { LOAD_STATE.get() }
#[inline] pub fn is_ready() -> bool { HOOKS.get().is_some() }
#[inline] pub fn is_stale() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
#[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }

pub fn take_pending_drops() -> Vec<PendingDrop> { PENDING_DROPS.with_borrow_mut(std::mem::take) }
pub fn take_pending_send_ids() -> Vec<PendingSendId> { PENDING_SEND_IDS.with_borrow_mut(std::mem::take) }
pub fn take_pending_steers() -> Vec<PendingSteer> { PENDING_STEERS.with_borrow_mut(std::mem::take) }
pub fn take_pending_remaps() -> Vec<PendingRemap> { PENDING_REMAPS.with_borrow_mut(std::mem::take) }

pub fn clear_pending_non_drops() {
    PENDING_STEERS.with_borrow_mut(Vec::clear);
    PENDING_REMAPS.with_borrow_mut(Vec::clear);
}

/// Clears transient deferred state when the window closes before the chunk settles.
pub fn reset_on_close() {
    DEFERRED_RENDERED.set(false);
    PENDING_DROPS.with_borrow_mut(Vec::clear);
    PENDING_SEND_IDS.with_borrow_mut(Vec::clear);
    clear_pending_non_drops();
    if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
        LOAD_STATE.set(LoadState::Idle);
    }
}

/// Installs the live `SendFailedHooks` table (idempotent) for host `H`.
#[inline(never)]
pub fn install_for<H: SendFailedHost + 'static>() {
    if HOOKS.get().is_none() { HOOKS.set(Some(cold::build::<H>())); }
    LOAD_REQ.set(false);
    RETRY_REQ.set(false);
    set_state(LoadState::Ready);
}

#[inline]
pub fn subscribe_ready() {
    READY_GEN.with(|cell| Tracked::token(cell).record());
    MEMO_GEN.with(rune::memo::track_generation);
}

/// Requests chunk download from `Idle`. Returns `true` when a host wake callback is registered.
pub fn request_load() -> bool {
    if LOAD_STATE.get() == LoadState::Idle && !LOAD_REQ.replace(true) {
        if let Some(wake) = HOST_WAKE.get() {
            wake();
            return true;
        }
        return false;
    }
    HOST_WAKE.get().is_some()
}

/// Requests a retry after a transient load failure. Returns `true` when a host wake callback ran.
pub fn request_retry() -> bool {
    if !matches!(LOAD_STATE.get(), LoadState::Failed { stale: false }) { return false; }
    RETRY_REQ.set(true);
    LOAD_REQ.set(true);
    set_state(LoadState::Loading);
    if let Some(wake) = HOST_WAKE.get() {
        wake();
        return true;
    }
    false
}

/// Marks a deferred footer view as rendered, subscribes to readiness, and requests load when idle.
pub fn defer_load() -> bool {
    DEFERRED_RENDERED.set(true);
    subscribe_ready();
    request_load()
}

/// Returns a small phase tag subscribed to readiness for memoized `footer_version` callers.
pub fn state_tag() -> u64 {
    subscribe_ready();
    match LOAD_STATE.get() {
        LoadState::Idle if LOAD_REQ.get() => 1,
        LoadState::Idle => 0,
        LoadState::Loading => 1,
        LoadState::Ready => 2,
        LoadState::Failed { stale: false } => 3,
        LoadState::Failed { stale: true } => 4,
    }
}

/// Returns `true` when `sent` may display a status footer line and warrants loading `send_failed`.
pub fn needs_footer(sent: &Sent) -> bool {
    if matches!(sent.phase, Phase::Accepted | Phase::Preparing) { return false; }
    if !sent.journaled { return matches!(sent.phase, Phase::Unconfirmed { .. } | Phase::Failed { .. }); }
    if matches!(sent.phase, Phase::Sending { then: None, slow, .. } if !matches!(slow, SlowSend::Slow)) {
        return !sent.creates() && !sent.inbox;
    }
    true
}

/// Placeholder status label shown while `send_failed` downloads for `sent`.
pub fn loading_label(sent: &Sent) -> Option<&'static str> {
    match sent.state() {
        State::Failed => Some(t!("rune.send.failed")),
        State::Unconfirmed => Some(t!("rune.sendFailed.checkingDelivery")),
        State::Sending | State::Waiting if sent.journaled && !sent.inbox && !sent.creates() => Some(t!("rune.sendFailed.sending")),
        State::Sending | State::Waiting | State::Accepted => None,
    }
}

fn queue_send_id(host: &mut dyn SendFailedHost, id: &str, admitted: bool) -> bool {
    if id.is_empty() || host.unsent().get(id).is_none() { return false; }
    let base = host.outbox_server();
    PENDING_SEND_IDS.with_borrow_mut(|list| {
        if list.len() < MAX_PENDING_OPS {
            list.push((base, id.to_owned(), admitted));
        }
    });
    request_load();
    true
}

pub fn step_send(host: &mut dyn SendFailedHost, id: &str, event: Event) -> bool {
    HOOKS.get().is_some_and(|h| (h.step_send)(host, id, event))
}

pub fn send_failed(host: &mut dyn SendFailedHost, id: &str, error: &WireError) -> bool {
    if let Some(h) = HOOKS.get() { return (h.send_failed)(host, id, error); }
    if host.unsent().get(id).is_some() { request_load(); }
    false
}

pub fn check_sends(host: &mut dyn SendFailedHost) {
    if let Some(h) = HOOKS.get() { (h.check_sends)(host); return; }
    if host.unsent().waiting_for_link() { request_load(); }
}

pub fn poll_sends(host: &mut dyn SendFailedHost) -> bool {
    if let Some(h) = HOOKS.get() { return (h.poll_sends)(host); }
    if host.unsent_untracked().restores.iter().any(|r| r.ready()) { request_load(); }
    false
}

pub fn judge_sends_by_page(host: &mut dyn SendFailedHost, session: &str, messages: &[Message]) -> bool {
    if let Some(h) = HOOKS.get() { return (h.judge_sends_by_page)(host, session, messages); }
    if host.unsent().session_ids().next().is_none() { return false; }
    messages.iter().fold(false, |changed, message| changed | queue_send_id(host, message.id(), false))
}

pub fn judge_sends_by_inbox(host: &mut dyn SendFailedHost, session: &str, ids: &[String]) -> bool {
    if let Some(h) = HOOKS.get() { return (h.judge_sends_by_inbox)(host, session, ids); }
    if host.unsent().session_ids().next().is_none() { return false; }
    ids.iter().fold(false, |changed, id| {
        let present = host.inboxes().get(session).is_some_and(|ib| ib.item_revision(id).is_some());
        changed | (present && queue_send_id(host, id, true))
    })
}

pub fn admitted_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.admitted_send)(host, id); }
    queue_send_id(host, id, true)
}

pub fn drop_cancelled(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.drop_cancelled)(host, session, id); }
    if id.is_empty() || host.unsent_untracked().get(id).is_some_and(|s| s.session != session) {
        return false;
    }
    let loading = host.unsent_untracked().is_reading();
    let had = host.unsent_mut().take(id).is_some();
    if had {
        host.remove_transcript_echo(session, id);
        host.retain_echoes_without(id);
    }
    let base = (host.persists() && host.live_allow_send()).then(|| host.outbox_server()).flatten();
    if let Some(ref srv) = base {
        let (srv_owned, id_owned) = (srv.clone(), id.to_owned());
        host.with_storage(Box::new(move |st: &Storage| st.outbox().delete(&srv_owned, &id_owned, None)));
    }
    if !had && base.is_none() && !loading { return false; }
    let full = PENDING_DROPS.with_borrow_mut(|list| {
        if !list.iter().any(|(b, _, did)| b == &base && did == id) {
            list.push((base, session.to_owned(), id.to_owned()));
        }
        list.len() >= MAX_PENDING_DROPS
    });
    if had || loading || full { request_load(); }
    had
}

pub fn drop_session(host: &mut dyn SendFailedHost, session: &str) -> bool {
    HOOKS.get().is_some_and(|h| (h.drop_session)(host, session))
}

pub fn accept_send(host: &mut dyn SendFailedHost, id: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.accept_send)(host, id); }
    queue_send_id(host, id, false)
}

pub fn retry_send(host: &mut dyn SendFailedHost, id: &str) {
    if let Some(h) = HOOKS.get() { (h.retry_send)(host, id); return; }
    if host.unsent().get(id).is_some() { request_load(); }
}

pub fn edit_failed_send(host: &mut dyn SendFailedHost, id: &str) {
    if let Some(h) = HOOKS.get() { (h.edit_failed_send)(host, id); return; }
    if host.unsent().get(id).is_some() { request_load(); }
}

pub fn open_outbox(host: &mut dyn SendFailedHost) {
    if let Some(h) = HOOKS.get() { (h.open_outbox)(host); }
}

pub fn listen_outbox(host: &dyn SendFailedHost) {
    if let Some(h) = HOOKS.get() { (h.listen_outbox)(host); }
}

pub fn show_outbox(host: &mut dyn SendFailedHost) {
    if let Some(h) = HOOKS.get() { (h.show_outbox)(host); return; }
    if host.unsent().session_ids().next().is_some() { request_load(); }
}

pub fn enqueue_prepared(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    if let Some(h) = HOOKS.get() { return (h.enqueue_prepared)(host, sent, write); }
    request_load();
    false
}

pub fn release_prepared(host: &mut dyn SendFailedHost, id: &str, directory: Option<String>) {
    if let Some(h) = HOOKS.get() { (h.release_prepared)(host, id, directory); return; }
    if host.unsent().get(id).is_some() { request_load(); }
}

pub fn enqueue_prompt(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    if let Some(h) = HOOKS.get() { return (h.enqueue_prompt)(host, sent, write); }
    request_load();
    false
}

pub fn enqueue_prompt_first(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    if let Some(h) = HOOKS.get() { return (h.enqueue_prompt_first)(host, sent, write); }
    request_load();
    false
}

pub fn remap_first_after(host: &mut dyn SendFailedHost, session: &str, moved: &[(String, String)]) {
    if let Some(h) = HOOKS.get() { (h.remap_first_after)(host, session, moved); return; }
    if moved.is_empty() || !host.unsent().has_unresolved_for_session(session) { return; }
    let base = host.outbox_server();
    PENDING_REMAPS.with_borrow_mut(|list| {
        if list.len() < MAX_PENDING_OPS {
            list.push((base, session.to_owned(), moved.to_vec()));
        }
    });
    request_load();
}

pub fn steer_waiting_outbox(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.steer_waiting_outbox)(host, session, id); }
    let waiting = host.unsent().get(id).is_some_and(|s| {
        s.session == session && s.journaled && matches!(s.phase, Phase::Waiting { .. })
    });
    if !waiting { return false; }
    let base = host.outbox_server();
    PENDING_STEERS.with_borrow_mut(|list| {
        if list.len() < MAX_PENDING_OPS && !list.iter().any(|(b, s, i)| b == &base && s == session && i == id) {
            list.push((base, session.to_owned(), id.to_owned()));
        }
    });
    request_load();
    true
}

pub fn tick_outbox(host: &mut dyn SendFailedHost, tx: &mut Tx) -> bool {
    if let Some(h) = HOOKS.get() { return (h.tick_outbox)(host, tx); }
    let unsent = host.unsent_untracked();
    if unsent.session_ids().next().is_some() && (unsent.waiting_for_link() || unsent.slow_writes(host.clock())) {
        request_load();
    }
    false
}

pub fn pump_outbox(host: &mut dyn SendFailedHost) -> bool {
    if let Some(h) = HOOKS.get() { return (h.pump_outbox)(host); }
    if host.unsent().waiting_for_link() { request_load(); }
    false
}

pub fn restore_draft(host: &mut dyn SendFailedHost, sent: Sent) {
    if let Some(h) = HOOKS.get() { (h.restore_draft)(host, sent); return; }
    request_load();
}

pub fn retry_restored(host: &mut dyn SendFailedHost) -> bool {
    HOOKS.get().is_some_and(|h| (h.retry_restored)(host))
}

pub fn outbox_action(host: &mut dyn SendFailedHost, id: &str, action: &str) {
    if let Some(h) = HOOKS.get() { (h.outbox_action)(host, id, action); return; }
    if host.unsent().durable(id).is_some() { request_load(); }
}

pub fn footer_version(host: &dyn SendFailedHost, id: &str) -> u64 {
    if let Some(h) = HOOKS.get() { return (h.footer_version)(host, id); }
    let Some(sent) = host.unsent().get(id) else { return 0 };
    if !needs_footer(sent) { return 0; }
    state_tag() | ((sent.state() as u64) << 4) | 8
}

pub fn footer<H: SendFailedHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    if let Some(h) = HOOKS.get() { return (h.footer)(host as &dyn Any, p, id); }
    let sent = host.unsent().get(id)?;
    if !needs_footer(sent) { return None; }
    defer_load();
    footer_placeholder::<H>(p, id, sent, LOAD_STATE.get())
}

fn footer_placeholder<H: SendFailedHost + 'static>(p: &Pal, id: &str, sent: &Sent, state: LoadState) -> Option<El> {
    let label = match state {
        LoadState::Failed { stale } => {
            let (status, key, btn) = if stale {
                (t!("plugin.browser.failed.generic.description"), "sf-footer-reload", t!("rune.plugins.reload"))
            } else {
                (t!("rune.send.failed"), "sf-footer-retry", t!("common.retry"))
            };
            let action = row().key(key).role("button").label_static(btn).help(btn)
                .h(20.0).px(6.0).center().radius(4.0)
                .hover(p.hover).press(p.pressed).focus_inset(p)
                .on_press(move |s: &mut H, tx: &mut Tx| {
                    tx.instant();
                    if stale {
                        if let Some(reload) = HOST_RELOAD.get() { reload(s); }
                        return;
                    }
                    request_retry();
                })
                .child(text(btn).font(UI_SMALL).color(p.text));
            return Some(with_prefixed_key("send-status-", id, |k| row().key(k)).h(20.0).gap(8.0).center_y()
                .child(text(status).font(UI_SMALL).color(p.faint)).child(action));
        }
        LoadState::Idle | LoadState::Loading | LoadState::Ready => loading_label(sent)?,
    };
    Some(with_prefixed_key("send-status-", id, |k| row().key(k)).h(20.0).gap(8.0).center_y()
        .child(text(label).font(UI_SMALL).color(p.faint)))
}

/// Cold submodule bindings reachable exclusively through [`install_for`].
mod cold {
    use std::any::Any;

    use opencode_ui::palette::Pal;
    use rune::El;

    use super::SendFailedHooks;
    use crate::send_failed::{SendFailedHost, ops, outbox, view};

    fn footer_hook<H: SendFailedHost + 'static>(host: &dyn Any, p: &Pal, id: &str) -> Option<El> {
        host.downcast_ref::<H>().and_then(|s| view::footer(s, p, id))
    }

    pub(super) fn build<H: SendFailedHost + 'static>() -> SendFailedHooks {
        SendFailedHooks {
            step_send: ops::step_send,
            send_failed: ops::send_failed,
            check_sends: ops::check_sends,
            poll_sends: ops::poll_sends,
            judge_sends_by_page: ops::judge_sends_by_page,
            judge_sends_by_inbox: ops::judge_sends_by_inbox,
            admitted_send: ops::admitted_send,
            drop_cancelled: ops::drop_cancelled,
            drop_session: outbox::drop_session,
            accept_send: ops::accept_send,
            retry_send: ops::retry_send,
            edit_failed_send: ops::edit_failed_send,
            open_outbox: outbox::open_outbox,
            listen_outbox: outbox::listen_outbox,
            show_outbox: outbox::show_outbox,
            enqueue_prepared: outbox::enqueue_prepared,
            release_prepared: outbox::release_prepared,
            enqueue_prompt: outbox::enqueue_prompt,
            enqueue_prompt_first: outbox::enqueue_prompt_first,
            remap_first_after: outbox::remap_first_after,
            steer_waiting_outbox: outbox::steer_waiting_outbox,
            tick_outbox: outbox::tick_outbox,
            pump_outbox: outbox::pump_outbox,
            restore_draft: outbox::restore_draft,
            retry_restored: outbox::retry_restored,
            outbox_action: outbox::outbox_action,
            footer: footer_hook::<H>,
            footer_version: view::footer_version,
        }
    }
}
