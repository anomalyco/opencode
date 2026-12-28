//! The accounts step: switching, renaming, removing and adding a connected integration's accounts.

#[cfg(not(target_arch = "wasm32"))]
use super::connect::connect_transition;
#[cfg(not(target_arch = "wasm32"))]
use super::{after_accounts, with_step};
use super::{AccountAction, CLAUDE, ClaudePhase, Dialog, Effect, Event, Provider, ReturnTo, Step, Transition};
#[cfg(target_arch = "wasm32")]
use crate::accounts_split::AccountsCoreOps;
#[cfg(not(target_arch = "wasm32"))]
use crate::machine::{self as conn, Event as ConnEvent};
use crate::machine::State as Conn;

#[derive(Clone, Copy)]
struct Ops {
    clone_dialog: fn(&Dialog) -> Dialog,
    clone_conn: fn(&Conn) -> Conn,
    with_step: fn(&Dialog, &Provider, Step) -> Dialog,
    close_last: fn(&Dialog, &Provider, Conn) -> Dialog,
    after_accounts: fn(&Provider, AccountAction, Conn) -> Step,
    method_count: fn(&Conn) -> usize,
    add_single: fn(&Dialog, &Provider, &Step, &Conn) -> Transition,
}

#[cfg(not(target_arch = "wasm32"))]
fn native_ops() -> Ops {
    Ops {
        clone_dialog: Dialog::clone,
        clone_conn: Conn::clone,
        with_step,
        close_last: |d, p, connect| {
            let step = Step::Accounts { action: AccountAction::Idle, connect };
            Dialog { provider: Some(Provider { step, closed: true, ..p.clone() }), ..d.clone() }
        },
        after_accounts,
        method_count: |c| conn::catalog(c).map_or(0, |cat| cat.methods.len()),
        add_single: |d, p, step, connect| {
            let result = conn::transition(connect, ConnEvent::MethodSelected(0));
            connect_transition(d, p, step, result, None)
        },
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn account(d: &Dialog, p: &Provider, action: &AccountAction, connect: &Conn, e: Event) -> Transition {
    account_with(d, p, action, connect, e, native_ops())
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn account(
    d: &Dialog,
    p: &Provider,
    action: &AccountAction,
    connect: &Conn,
    e: Event,
    core: AccountsCoreOps,
) -> Transition {
    account_with(
        d,
        p,
        action,
        connect,
        e,
        Ops {
            clone_dialog: core.clone_dialog,
            clone_conn: core.clone_conn,
            with_step: core.with_step,
            close_last: core.close_last_account,
            after_accounts: core.after_accounts,
            method_count: core.conn_method_count,
            add_single: core.account_add_single,
        },
    )
}

fn account_with(d: &Dialog, p: &Provider, action: &AccountAction, connect: &Conn, e: Event, ops: Ops) -> Transition {
    let busy = matches!(action, AccountAction::Activating { .. } | AccountAction::Removing { .. });
    let set = |a: AccountAction| {
        ((ops.with_step)(d, p, Step::Accounts { action: a, connect: (ops.clone_conn)(connect) }), vec![])
    };
    let same = || ((ops.clone_dialog)(d), vec![]);
    let remove = |id: String| {
        let attempt = d.attempt + 1;
        let last = p.accounts.count == 1;
        let step = Step::Accounts {
            action: AccountAction::Removing { attempt, account: id.clone(), last },
            connect: (ops.clone_conn)(connect),
        };
        let next = Dialog { attempt, ..(ops.with_step)(d, p, step) };
        (next, vec![Effect::AccountRemove { session: d.session, attempt, provider: p.id.clone(), account: id, last }])
    };
    match e {
        Event::AccountSettled { session, attempt } => {
            let a = match action {
                AccountAction::Activating { attempt, .. } | AccountAction::Removing { attempt, .. } => *attempt,
                _ => return same(),
            };
            if session != d.session || attempt != a {
                return same();
            }
            // Removing the last account disconnects the integration: the dialog is done.
            if matches!(action, AccountAction::Removing { last: true, .. }) && p.accounts.count == 0 {
                return ((ops.close_last)(d, p, (ops.clone_conn)(connect)), vec![Effect::Close]);
            }
            ((ops.with_step)(d, p, (ops.after_accounts)(p, AccountAction::Idle, (ops.clone_conn)(connect))), vec![])
        }
        _ if busy => same(),
        Event::RenameStarted(id) => set(AccountAction::Renaming(id)),
        Event::RenameClosed if matches!(action, AccountAction::Renaming(_)) => set(AccountAction::Idle),
        Event::RemovePrompted(id) => set(AccountAction::Confirming(id)),
        Event::RemoveCancelled if matches!(action, AccountAction::Confirming(_)) => set(AccountAction::Idle),
        Event::ActivateRequested(id) if p.accounts.active.as_deref() != Some(id.as_str()) => {
            let attempt = d.attempt + 1;
            let step = Step::Accounts {
                action: AccountAction::Activating { attempt, account: id.clone() },
                connect: (ops.clone_conn)(connect),
            };
            let next = Dialog { attempt, ..(ops.with_step)(d, p, step) };
            (next, vec![Effect::AccountActivate { session: d.session, attempt, provider: p.id.clone(), account: id }])
        }
        Event::RemoveConfirmed(id) if *action == AccountAction::Confirming(id.clone()) => remove(id),
        Event::RemoveRequested(id) if *action == AccountAction::Idle => remove(id),
        Event::AccountAdd => {
            if p.id == CLAUDE {
                let step = Step::Claude {
                    back: ReturnTo::Accounts,
                    phase: ClaudePhase::Idle,
                    connect: (ops.clone_conn)(connect),
                };
                return ((ops.with_step)(d, p, step), vec![]);
            }
            let methods = (ops.method_count)(connect);
            if methods == 0 {
                return same();
            }
            let step = Step::Connect { back: ReturnTo::Accounts, copied: None, connect: (ops.clone_conn)(connect) };
            if methods > 1 {
                return ((ops.with_step)(d, p, step), vec![]);
            }
            let next_dialog = (ops.with_step)(
                d,
                p,
                Step::Connect { back: ReturnTo::Accounts, copied: None, connect: (ops.clone_conn)(connect) },
            );
            (ops.add_single)(&next_dialog, p, &step, connect)
        }
        _ => same(),
    }
}
