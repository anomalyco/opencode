//! The accounts step: switching, renaming, removing and adding a connected integration's accounts.

use super::connect::connect_transition;
use super::{
    AccountAction, CLAUDE, ClaudePhase, Dialog, Effect, Event, Mode, Provider, ReturnTo, Step, Transition, after_accounts, with_step,
};
use crate::machine::{self as conn, Event as ConnEvent, State as Conn};

pub(super) fn account(d: &Dialog, p: &Provider, action: &AccountAction, connect: &Conn, e: Event) -> Transition {
    let busy = matches!(action, AccountAction::Activating { .. } | AccountAction::Removing { .. });
    let set = |a: AccountAction| (with_step(d, p, Step::Accounts { action: a, connect: connect.clone() }), vec![]);
    let same = (d.clone(), vec![]);
    let remove = |id: String| {
        let attempt = d.attempt + 1;
        let last = p.accounts.count == 1;
        let step = Step::Accounts { action: AccountAction::Removing { attempt, account: id.clone(), last }, connect: connect.clone() };
        let next = Dialog { attempt, ..with_step(d, p, step) };
        (next, vec![Effect::AccountRemove { session: d.session, attempt, provider: p.id.clone(), account: id, last }])
    };
    match e {
        Event::AccountSettled { session, attempt } => {
            let a = match action {
                AccountAction::Activating { attempt, .. } | AccountAction::Removing { attempt, .. } => *attempt,
                _ => return same,
            };
            if session != d.session || attempt != a {
                return same;
            }
            // Removing the last account disconnects the integration: the dialog is done.
            if matches!(action, AccountAction::Removing { last: true, .. }) && p.accounts.count == 0 {
                let step = Step::Accounts { action: AccountAction::Idle, connect: connect.clone() };
                return (Dialog { mode: Mode::Provider(Box::new(Provider { step, closed: true, ..p.clone() })), ..d.clone() }, vec![Effect::Close]);
            }
            (with_step(d, p, after_accounts(p, AccountAction::Idle, connect.clone())), vec![])
        }
        _ if busy => same,
        Event::RenameStarted(id) => set(AccountAction::Renaming(id)),
        Event::RenameClosed if matches!(action, AccountAction::Renaming(_)) => set(AccountAction::Idle),
        Event::RemovePrompted(id) => set(AccountAction::Confirming(id)),
        Event::RemoveCancelled if matches!(action, AccountAction::Confirming(_)) => set(AccountAction::Idle),
        Event::ActivateRequested(id) if p.accounts.active.as_deref() != Some(id.as_str()) => {
            let attempt = d.attempt + 1;
            let step = Step::Accounts { action: AccountAction::Activating { attempt, account: id.clone() }, connect: connect.clone() };
            let next = Dialog { attempt, ..with_step(d, p, step) };
            (next, vec![Effect::AccountActivate { session: d.session, attempt, provider: p.id.clone(), account: id }])
        }
        Event::RemoveConfirmed(id) if *action == AccountAction::Confirming(id.clone()) => remove(id),
        Event::RemoveRequested(id) if *action == AccountAction::Idle => remove(id),
        Event::AccountAdd => {
            if p.id == CLAUDE {
                return (with_step(d, p, Step::Claude { back: ReturnTo::Accounts, phase: ClaudePhase::Idle, connect: connect.clone() }), vec![]);
            }
            let methods = conn::catalog(connect).map_or(0, |c| c.methods.len());
            if methods == 0 {
                return same;
            }
            let step = Step::Connect { back: ReturnTo::Accounts, copied: None, connect: connect.clone() };
            if methods > 1 {
                return (with_step(d, p, step), vec![]);
            }
            let result = conn::transition(connect, ConnEvent::MethodSelected(0));
            connect_transition(&with_step(d, p, step.clone()), p, &step, result, None)
        }
        _ => same,
    }
}
