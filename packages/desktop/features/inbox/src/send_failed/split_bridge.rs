//! Safe function-pointer hook table, load-state tracking, and unloaded placeholders for lazy
//! `send_failed` WebAssembly loading (`ops`, `outbox`, `receipt`, `row::sent`, `store` reads, and
//! `view`).
//!
//! Compiled strictly under `target_arch = "wasm32"` because `opencode-feature-inbox` has no
//! `build.rs` check-cfg for split web builds. Native builds bypass this module completely.
//! `opencode-desktop` calls [`install_for`] synchronously before Frame 0 on unsplit `wasm32`
//! builds and exclusively from its lazy `send_failed` loader on split builds. `opencode-desktop`
//! owns the durable unloaded FIFO queue and cancellation fences (`INBOX_SPLIT`); `STAGED` is only
//! a transient single-call transit buffer drained into it immediately on return from `&mut App`
//! entrypoints or host wakes.

#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::{Cell, RefCell};
use std::collections::VecDeque;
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

use super::machine::{Event, Operation};
use super::{Phase, SendFailedHost, Sent, SlowSend, State};

/// Soft flush threshold (and hard cap when the loader is already failed/stalled) for buffered drops.
pub const MAX_PENDING_DROPS: usize = 256;

/// Lossless, FIFO-ordered deferred operation recorded when `inbox` calls `send_failed` while unloaded.
pub enum BridgeOp {
    SendId { base: Option<String>, id: String, admitted: bool },
    Steer { base: Option<String>, session: String, id: String },
    Remap { base: Option<String>, session: String, moved: Vec<(String, String)> },
    Enqueue { base: Option<String>, sent: Sent, write: Write, first: bool, prepared: bool },
}

/// Transient hand-off entry drained into `opencode-desktop`'s single `INBOX_SPLIT` owner.
pub enum StagedOp {
    Drop { base: Option<String>, session: String, id: String },
    DropSession { base: Option<String>, session: String },
    Op(BridgeOp),
}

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
    drop_session: StrBoolFn,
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
    static HAS_STAGED: Cell<bool> = const { Cell::new(false) };
    static STAGED: RefCell<VecDeque<StagedOp>> = const { RefCell::new(VecDeque::new()) };
}

/// Composes sequential `(old_id, new_id)` anchor remaps into `acc` without losing any mapping.
pub fn compose_remaps(acc: &mut Vec<(String, String)>, moved: &[(String, String)]) {
    for (old, next) in moved {
        let mut chained = false;
        for (_, cur) in acc.iter_mut() {
            if cur == old {
                cur.clone_from(next);
                chained = true;
            }
        }
        if !chained { acc.push((old.clone(), next.clone())); }
    }
}

/// Registers host callbacks used to schedule chunk loads or reload after a stale-build failure.
pub fn register_host(wake: fn(), reload: fn(&mut dyn Any)) {
    HOST_WAKE.set(Some(wake));
    HOST_RELOAD.set(Some(reload));
}

/// Invokes the registered host wake callback (coalesced by `HookSplitDriver`) without changing `LOAD_REQ`.
#[inline]
pub fn wake_host() {
    if let Some(wake) = HOST_WAKE.get() { wake(); }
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
#[inline] pub fn is_failed() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { .. }) }
#[inline] pub fn is_stale() -> bool { matches!(LOAD_STATE.get(), LoadState::Failed { stale: true }) }
#[inline] pub fn has_request() -> bool { LOAD_REQ.get() || RETRY_REQ.get() }
pub fn take_requests() -> (bool, bool) { (LOAD_REQ.replace(false), RETRY_REQ.replace(false)) }
#[inline] pub fn has_deferred() -> bool { DEFERRED_RENDERED.get() }
#[inline] pub fn take_deferred() -> bool { DEFERRED_RENDERED.replace(false) }
#[inline] pub fn has_staged() -> bool { HAS_STAGED.get() }

/// Drains all staged transit entries in strict FIFO order into `opencode-desktop`'s queue owner.
pub fn take_staged() -> VecDeque<StagedOp> {
    HAS_STAGED.set(false);
    STAGED.with_borrow_mut(std::mem::take)
}

/// Clears transient deferred state when the window closes before the chunk settles.
pub fn reset_on_close() {
    DEFERRED_RENDERED.set(false);
    HAS_STAGED.set(false);
    STAGED.with_borrow_mut(VecDeque::clear);
    if !matches!(LOAD_STATE.get(), LoadState::Ready | LoadState::Failed { stale: true }) {
        LOAD_STATE.set(LoadState::Idle);
    }
}

/// Installs the live `SendFailedHooks` table (idempotent) for host `H` (single readiness commit point).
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

fn write_to_operation(w: &Write, first: bool) -> Option<Operation> {
    let op = match w {
        Write::Send { .. } => Operation::Send,
        Write::StartAs { directory, .. } => Operation::Start(directory.clone()),
        Write::StartInNewWorktree { project, from, branch, .. } => Operation::Worktree { project: project.clone(), from: from.clone(), branch: branch.clone() },
        Write::SendFromRevert { .. } => Operation::Revert,
        _ => return None,
    };
    Some(if first { op.into_first() } else { op })
}

fn outbox_base(host: &dyn SendFailedHost) -> Option<String> {
    (host.persists() && host.live_allow_send()).then(|| host.outbox_server()).flatten()
}

fn queue_enqueue(host: &mut dyn SendFailedHost, sent: Sent, write: Write, first: bool, prepared: bool) -> bool {
    let Some(op) = write_to_operation(&write, first) else { return false };
    if is_stale() {
        host.toast_fail(t!("prompt.toast.promptSendFailed.title").into(), t!("plugin.browser.failed.generic.description").into());
        return false;
    }
    let offline = host.is_reconnect_down() || host.live_writer().is_none();
    let why = if offline { super::reason::WAITING_FOR_CONNECTION.to_owned() } else { String::new() };
    let mut placeholder = sent.clone();
    placeholder.operation = op;
    placeholder.phase = if prepared { Phase::Preparing } else { Phase::Waiting { why } };
    let base = outbox_base(host);
    if let Some(ref srv) = base {
        placeholder.journaled = true;
        let (srv_owned, snap) = (srv.clone(), placeholder.clone());
        host.with_storage(Box::new(move |st: &Storage| {
            st.outbox().put(Box::new(move || super::row::build(srv_owned, snap)), None);
        }));
    }
    host.unsent_mut().note(placeholder);
    STAGED.with_borrow_mut(|q| q.push_back(StagedOp::Op(BridgeOp::Enqueue { base, sent, write, first, prepared })));
    HAS_STAGED.set(true);
    if is_failed() { request_retry(); } else { request_load(); }
    true
}

fn queue_send_id(host: &mut dyn SendFailedHost, id: &str, admitted: bool) -> bool {
    if id.is_empty() || host.unsent().get(id).is_none() || is_stale() { return false; }
    let base = outbox_base(host);
    STAGED.with_borrow_mut(|q| {
        for item in q.iter_mut() {
            if let StagedOp::Op(BridgeOp::SendId { base: b, id: i, admitted: a }) = item && b == &base && i == id {
                *a = *a && admitted;
                return;
            }
        }
        q.push_back(StagedOp::Op(BridgeOp::SendId { base, id: id.to_owned(), admitted }));
    });
    HAS_STAGED.set(true);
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
    let base = outbox_base(host);
    if let Some(ref srv) = base {
        let (srv_owned, id_owned) = (srv.clone(), id.to_owned());
        host.with_storage(Box::new(move |st: &Storage| st.outbox().delete(&srv_owned, &id_owned, None)));
    }
    let mut matched_staged = false;
    let mut staged_durable = false;
    let mut full = false;
    STAGED.with_borrow_mut(|q| {
        q.retain(|item| match item {
            StagedOp::Op(BridgeOp::Enqueue { base: b, sent, .. }) if b == &base && sent.id == id => {
                matched_staged = true;
                staged_durable |= b.is_some();
                false
            }
            StagedOp::Op(BridgeOp::SendId { base: b, id: i, .. } | BridgeOp::Steer { base: b, id: i, .. }) if b == &base && i == id => false,
            _ => true,
        });
        if (!had && base.is_none() && !loading) || (matched_staged && !staged_durable) {
            HAS_STAGED.set(!q.is_empty());
            return;
        }
        let covered = q.iter().any(|item| matches!(item, StagedOp::DropSession { base: b, session: s } if b == &base && s == session))
            || q.iter().any(|item| matches!(item, StagedOp::Drop { base: b, id: i, .. } if b == &base && i == id));
        let drops = q.iter().filter(|item| matches!(item, StagedOp::Drop { .. })).count();
        if !covered {
            if drops >= MAX_PENDING_DROPS && is_failed() && let Some(pos) = q.iter().position(|item| matches!(item, StagedOp::Drop { .. })) {
                let _evicted = q.remove(pos);
            }
            q.push_back(StagedOp::Drop { base, session: session.to_owned(), id: id.to_owned() });
        }
        full = drops + usize::from(!covered) >= MAX_PENDING_DROPS;
        HAS_STAGED.set(true);
    });
    if had || loading || full { request_load(); }
    if had || matched_staged { wake_host(); }
    had || matched_staged
}

pub fn drop_session(host: &mut dyn SendFailedHost, session: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.drop_session)(host, session); }
    if session.is_empty() { return false; }
    let base = outbox_base(host);
    STAGED.with_borrow_mut(|q| {
        q.retain(|item| !match item {
            StagedOp::Drop { base: b, session: s, .. } => b == &base && s == session,
            StagedOp::Op(BridgeOp::Steer { base: b, session: s, .. } | BridgeOp::Remap { base: b, session: s, .. }) => b == &base && s == session,
            StagedOp::Op(BridgeOp::Enqueue { base: b, sent, .. }) => b == &base && sent.session == session,
            StagedOp::DropSession { .. } | StagedOp::Op(BridgeOp::SendId { .. }) => false,
        });
        if !q.iter().any(|item| matches!(item, StagedOp::DropSession { base: b, session: s } if b == &base && s == session)) {
            q.push_back(StagedOp::DropSession { base, session: session.to_owned() });
        }
        HAS_STAGED.set(true);
    });
    wake_host();
    false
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
    queue_enqueue(host, sent, write, false, true)
}

pub fn release_prepared(host: &mut dyn SendFailedHost, id: &str, directory: Option<String>) {
    if let Some(h) = HOOKS.get() { (h.release_prepared)(host, id, directory); return; }
    if host.unsent().get(id).is_some() { request_load(); }
}

pub fn enqueue_prompt(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    if let Some(h) = HOOKS.get() { return (h.enqueue_prompt)(host, sent, write); }
    queue_enqueue(host, sent, write, false, false)
}

pub fn enqueue_prompt_first(host: &mut dyn SendFailedHost, sent: Sent, write: Write) -> bool {
    if let Some(h) = HOOKS.get() { return (h.enqueue_prompt_first)(host, sent, write); }
    queue_enqueue(host, sent, write, true, false)
}

pub fn remap_first_after(host: &mut dyn SendFailedHost, session: &str, moved: &[(String, String)]) {
    if let Some(h) = HOOKS.get() { (h.remap_first_after)(host, session, moved); return; }
    if moved.is_empty() || !host.unsent().has_unresolved_for_session(session) { return; }
    if is_stale() {
        host.toast_fail(t!("rune.queue.changeFailed").into(), t!("plugin.browser.failed.generic.description").into());
        return;
    }
    let base = outbox_base(host);
    STAGED.with_borrow_mut(|q| {
        if let Some(StagedOp::Op(BridgeOp::Remap { base: b, session: s, moved: acc })) = q.back_mut()
            && b == &base
            && s == session
        {
            compose_remaps(acc, moved);
            return;
        }
        q.push_back(StagedOp::Op(BridgeOp::Remap { base, session: session.to_owned(), moved: moved.to_vec() }));
    });
    HAS_STAGED.set(true);
    request_load();
}

pub fn steer_waiting_outbox(host: &mut dyn SendFailedHost, session: &str, id: &str) -> bool {
    if let Some(h) = HOOKS.get() { return (h.steer_waiting_outbox)(host, session, id); }
    let waiting = host.unsent().get(id).is_some_and(|s| {
        s.session == session && s.journaled && matches!(s.phase, Phase::Waiting { .. })
    });
    if !waiting { return false; }
    if is_stale() {
        host.toast_fail(t!("rune.queue.changeFailed").into(), t!("plugin.browser.failed.generic.description").into());
        return true;
    }
    let base = outbox_base(host);
    STAGED.with_borrow_mut(|q| {
        if !q.iter().any(|item| matches!(item, StagedOp::Op(BridgeOp::Steer { base: b, session: s, id: i }) if b == &base && s == session && i == id)) {
            q.push_back(StagedOp::Op(BridgeOp::Steer { base, session: session.to_owned(), id: id.to_owned() }));
        }
    });
    HAS_STAGED.set(true);
    if is_failed() { request_retry(); } else { request_load(); }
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
