//! Per-message send status footer for unsent, checking, slow, and failed prompts.
//!
//! State lookup and action handlers operate on `&dyn SendFailedHost` / `&mut dyn SendFailedHost`.
//! Generic `H: SendFailedHost + 'static` bounds appear strictly on `rune::El` view wrappers and
//! delegate 1-line to non-generic functions.

use std::hash::{DefaultHasher, Hash, Hasher};

use rune::{El, Tx, row, text};
use opencode_ui::palette::Pal;
use opencode_ui::style::UI_SMALL;
use opencode_ui::virtual_key::with_prefixed_key;

use super::{AfterCheck, Phase, SendFailedHost, State};

struct FooterSpec {
    label: String,
    actions: FooterActions,
}

enum FooterActions {
    None,
    OutboxRetry,
    LocalFailed { can_edit: bool },
}

// The pending run and queue already name an ordinary wait. A restored
// outbox row outside the inbox still needs its own caption.
#[inline]
fn in_inbox(host: &dyn SendFailedHost, sent: &super::Sent) -> bool {
    host.inboxes()
        .get(&sent.session)
        .is_some_and(|i| !i.items.is_empty() && i.item_revision(&sent.id).is_some())
}

fn footer_spec(host: &dyn SendFailedHost, id: &str) -> Option<FooterSpec> {
    let sent = host.unsent().get(id)?;
    let state = sent.state();
    if sent.journaled && sent.phase != Phase::Accepted {
        let label = match &sent.phase {
            Phase::Sending { then: Some(AfterCheck::Edit), .. } | Phase::Unconfirmed { then: Some(AfterCheck::Edit), .. } => opencode_i18n::t!("rune.sendFailed.checkingBeforeEdit").into(),
            Phase::Sending { then: Some(AfterCheck::Delete), .. } | Phase::Unconfirmed { then: Some(AfterCheck::Delete), .. } => opencode_i18n::t!("rune.sendFailed.checkingBeforeDelete").into(),
            // After five seconds, show the delay even on a new session's first prompt.
            Phase::Sending { then: None, slow: super::SlowSend::Slow, .. } => opencode_i18n::t!("rune.send.slow").into(),
            // New-session starts already have a live status lane ("Starting session" while in
            // `Starts`, and "Working" via `App::session_busy` after `session.created` promotion
            // or relaunch), matching `Phase::Preparing` and official Desktop
            // (`packages/app/src/new-session/machine.ts`).
            Phase::Sending { then: None, .. } if sent.creates() || in_inbox(host, sent) => return None,
            Phase::Sending { then: None, .. } => opencode_i18n::t!("rune.sendFailed.sending").into(),
            Phase::Waiting { why } if why == super::reason::WAITING_FOR_CONNECTION => opencode_i18n::t!("rune.sendFailed.waitingForConnection").into(),
            Phase::Waiting { why } if !why.is_empty() => opencode_i18n::t!("rune.sendFailed.retrying", why = super::reason::localize(why)),
            // The inbox or session-start lane already represents an ordinary wait.
            Phase::Waiting { .. } if in_inbox(host, sent) || (sent.creates() && host.is_session_starting(&sent.session)) => return None,
            Phase::Waiting { .. } => opencode_i18n::t!("rune.sendFailed.waitingToSend").into(),
            Phase::Unconfirmed { why, .. } if why.is_empty() => opencode_i18n::t!("rune.sendFailed.checkingDelivery").into(),
            Phase::Unconfirmed { why, .. } => opencode_i18n::t!("rune.sendFailed.checkingDeliveryWithReason", why = super::reason::localize(why)),
            Phase::Failed { why, .. } => opencode_i18n::t!("rune.sendFailed.notSent", why = super::reason::localize(why)),
            // The session's own status line says what it waits for.
            Phase::Accepted | Phase::Preparing => return None,
        };
        let actions = if state == State::Failed { FooterActions::OutboxRetry } else { FooterActions::None };
        return Some(FooterSpec { label, actions });
    }
    let label = match state {
        State::Unconfirmed => opencode_i18n::t!("rune.send.unconfirmed").to_owned(),
        State::Failed => opencode_i18n::t!("rune.send.failed").to_owned(),
        _ => return None,
    };
    let actions = if state == State::Failed {
        FooterActions::LocalFailed { can_edit: host.composer().text.is_empty() && !host.composer_has_attachments() }
    } else {
        FooterActions::None
    };
    Some(FooterSpec { label, actions })
}

fn on_outbox_retry(host: &mut dyn SendFailedHost, id: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::outbox_action(host, id, "outbox-retry");
    #[cfg(not(target_arch = "wasm32"))]
    super::outbox_action(host, id, "outbox-retry");
}

fn on_retry_send(host: &mut dyn SendFailedHost, id: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::retry_send(host, id);
    #[cfg(not(target_arch = "wasm32"))]
    super::retry_send(host, id);
}

fn on_edit_failed_send(host: &mut dyn SendFailedHost, id: &str, tx: &mut Tx) {
    tx.instant();
    #[cfg(target_arch = "wasm32")]
    crate::ui_split_bridge::edit_failed_send(host, id);
    #[cfg(not(target_arch = "wasm32"))]
    super::edit_failed_send(host, id);
}

/// Fingerprint of [`footer`] for timeline row memoization (`TimelineHost::user_status_version`).
pub fn footer_version(host: &dyn SendFailedHost, id: &str) -> u64 {
    let version = footer_version_base(host, id);
    #[cfg(target_arch = "wasm32")]
    if version != 0 {
        let tag = crate::ui_split_bridge::footer_state_tag();
        if tag != 0 {
            let mixed = version ^ tag.wrapping_mul(0x9e37_79b9_7f4a_7c15);
            return if mixed == 0 { version ^ 0x10 } else { mixed };
        }
    }
    version
}

fn footer_version_base(host: &dyn SendFailedHost, id: &str) -> u64 {
    let Some(s) = host.unsent().get(id) else {
        return 0;
    };
    if s.journaled && s.phase != Phase::Accepted {
        let mut version = DefaultHasher::new();
        // Distinguish `Preparing` from `Waiting` (both map to `State::Waiting`), track
        // `creates()` (downgraded on `Found::Missing`), and only read `is_session_starting` for
        // creating empty-reason `Waiting` rows so other prompts do not subscribe to `Starts`.
        let preparing = matches!(s.phase, Phase::Preparing);
        let empty_wait = matches!(&s.phase, Phase::Waiting { why } if why.is_empty());
        let starting_wait = s.creates() && empty_wait && host.is_session_starting(&s.session);
        let slow = matches!(
            s.phase,
            Phase::Sending {
                slow: super::SlowSend::Slow,
                ..
            }
        );
        // Only read `inboxes` on the two `footer_spec` arms whose caption depends on `in_inbox`.
        let needs_inbox =
            (matches!(s.phase, Phase::Sending { then: None, .. }) && !slow && !s.creates())
                || (empty_wait && !starting_wait);
        (
            s.state(),
            preparing,
            s.then(),
            s.why(),
            slow,
            s.creates(),
            starting_wait,
            needs_inbox && in_inbox(host, s),
        )
            .hash(&mut version);
        return version.finish() | 8;
    }
    match s.state() {
        State::Unconfirmed => 1,
        State::Failed => {
            if host.composer().text.is_empty() && !host.composer_has_attachments() {
                2
            } else {
                3
            }
        }
        _ => 0,
    }
}

// Associated functions only (no `self` receiver) so the `wasm32` blanket `impl<H: 'static>` cannot
// match autoref on `&mut H` and trigger E0521; callers use explicit UFCS.
trait SendFailedViewHost: 'static + Sized {
    fn as_host(host: &Self) -> Option<&dyn SendFailedHost>;
    fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SendFailedHost));
}

#[cfg(not(target_arch = "wasm32"))]
impl<H: SendFailedHost + 'static> SendFailedViewHost for H {
    #[inline] fn as_host(host: &Self) -> Option<&dyn SendFailedHost> { Some(host) }
    #[inline] fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SendFailedHost)) { f(host); }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> SendFailedViewHost for H {
    #[inline] fn as_host(host: &Self) -> Option<&dyn SendFailedHost> { crate::ui_split_bridge::as_send_failed_host(host) }
    #[inline] fn with_host_mut(host: &mut Self, f: impl FnOnce(&mut dyn SendFailedHost)) { crate::ui_split_bridge::with_send_failed_host_mut(host, f); }
}

/// Status line under a user prompt bubble while sending, waiting, checking delivery, or failed.
pub fn footer<H: SendFailedHost + 'static>(host: &H, p: &Pal, id: &str) -> Option<El> {
    #[cfg(target_arch = "wasm32")]
    { crate::ui_split_bridge::footer(host, p, id) }
    #[cfg(not(target_arch = "wasm32"))]
    { footer_impl::<H>(host, p, id) }
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn footer_any<H: 'static>(host: &dyn std::any::Any, p: &Pal, id: &str) -> Option<El> {
    let host = host.downcast_ref::<H>()?;
    footer_impl::<H>(host, p, id)
}

#[inline(never)]
fn footer_impl<H: SendFailedViewHost>(host: &H, p: &Pal, id: &str) -> Option<El> {
    let spec = footer_spec(<H as SendFailedViewHost>::as_host(host)?, id)?;
    let mut line = with_prefixed_key("send-status-", id, |k| row().key(k)).h(20.0).gap(8.0).center_y().child(text(spec.label).font(UI_SMALL).color(p.faint));
    match spec.actions {
        FooterActions::None => {}
        FooterActions::OutboxRetry => {
            let id = id.to_owned();
            line = line.child(action::<H>(p, "retry-send", opencode_i18n::t!("rune.send.retry"), move |s, tx| <H as SendFailedViewHost>::with_host_mut(s, |h| on_outbox_retry(h, &id, tx))));
        }
        FooterActions::LocalFailed { can_edit } => {
            let retry = id.to_owned();
            line = line.child(action::<H>(p, "retry-send", opencode_i18n::t!("rune.send.retry"), move |s, tx| <H as SendFailedViewHost>::with_host_mut(s, |h| on_retry_send(h, &retry, tx))));
            if can_edit {
                let edit = id.to_owned();
                line = line.child(action::<H>(p, "edit-send", opencode_i18n::t!("common.edit"), move |s, tx| <H as SendFailedViewHost>::with_host_mut(s, |h| on_edit_failed_send(h, &edit, tx))));
            }
        }
    }
    Some(line)
}

fn action<H: SendFailedViewHost>(p: &Pal, key: &str, label: &str, run: impl Fn(&mut H, &mut Tx) + 'static) -> El {
    row()
        .key(key.to_owned())
        .role("button")
        .label(label.to_owned())
        .help(label.to_owned())
        .h(20.0)
        .px(4.0)
        .center_y()
        .radius(4.0)
        .hover(p.hover)
        .press(p.pressed)
        .on_press(move |s: &mut H, tx: &mut Tx| run(s, tx))
        .child(text(label.to_owned()).font(UI_SMALL).color(p.muted))
}
