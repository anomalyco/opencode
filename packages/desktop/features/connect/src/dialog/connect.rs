//! How a sign-in completes: the models step, and the connection that moves the dialog on.

use opencode_kit::integration::MethodKind;

use super::{CONSOLE, ClaudePhase, Dialog, Effect, Event, Mode, Provider, ReturnTo, Snapshot, Step, Transition, with_step, wrap};
use crate::machine::{self as conn, Effect as ConnEffect, State as Conn};

pub(super) fn models(d: &Dialog, p: &Provider, e: Event) -> Transition {
    match e {
        Event::ModelConfirmed(key) => {
            let next = Dialog { completed: true, mode: Mode::Provider(Box::new(Provider { closed: true, ..p.clone() })), ..d.clone() };
            (next, vec![Effect::Close, Effect::Apply { key, variant: None }])
        }
        _ => (d.clone(), vec![]),
    }
}

/// Applies a sign-in transition to the step; a sign-in that completes moves the dialog on.
pub(super) fn connect_transition(d: &Dialog, p: &Provider, step: &Step, (next, effects): conn::Transition, catalog: Option<Snapshot>) -> Transition {
    let complete = effects.iter().find_map(|e| match e {
        ConnEffect::Complete { method } => Some(method.clone()),
        _ => None,
    });
    let sharing = complete.as_ref().is_some_and(|m| p.id == "openai" && m.kind == MethodKind::Oauth && m.id.as_deref() == Some("chatgpt-token-sharing"));
    let marked = Dialog { chatgpt_welcome: d.chatgpt_welcome || sharing, ..d.clone() };
    let d = &marked;
    let out = wrap(d.session, &p.id, effects);
    if Some(&next) == step.connect() && complete.is_none() {
        return (d.clone(), out);
    }
    let moved = with_step(d, p, step.with_connect(next.clone()));
    if complete.is_none() {
        return (moved, out);
    }
    let notify = [out, vec![Effect::Connected(p.id.clone())]].concat();
    let back = if matches!(step, Step::Accounts { .. }) { ReturnTo::Picker } else { step.back() };
    if let Step::Claude { phase, .. } = step {
        // Each connect saves a new account, so the ones this check replaces go.
        let (check, replacing) = match phase {
            ClaudePhase::Starting { check, replacing } => (*check, replacing.clone()),
            _ => (d.attempt + 1, vec![]),
        };
        let step = Step::Claude { back, phase: ClaudePhase::Checking { check }, connect: next };
        let dialog = Dialog { attempt: d.attempt.max(check), ..with_step(d, p, step) };
        let replace = if replacing.is_empty() { vec![] } else { vec![Effect::ClaudeReplace(replacing)] };
        return (dialog, [notify, replace, vec![Effect::ClaudeTimer { session: d.session, check }]].concat());
    }
    // The model list shows only each family's newest by default: show what the connection unlocked.
    let reveal = [notify, vec![Effect::Reveal(p.id.clone())]].concat();
    let moved_p = moved.provider().cloned().unwrap_or_else(|| p.clone());
    if catalog.as_ref().is_some_and(|c| c.pending) {
        let step = Step::NoModels { back, pending: true, connect: next };
        return (with_step(&moved, &moved_p, step), reveal);
    }
    // A sign-in with a preset default model selects it and closes instead of opening the Models step
    // (`packages/app/src/providers/connect/dialog-machine.ts:758-767`, `opencode#67447`).
    if let Some(choice) = catalog.as_ref().and_then(|c| c.sign_in_model.clone()) {
        let done = Dialog { completed: true, mode: Mode::Provider(Box::new(Provider { closed: true, ..moved_p })), ..moved };
        return (
            done,
            [
                reveal,
                vec![
                    Effect::Toast(p.id.clone()),
                    Effect::Close,
                    Effect::Apply { key: choice.key, variant: choice.variant },
                ],
            ]
            .concat(),
        );
    }
    let (dialog, effects) = finish(&moved, &moved_p, catalog.is_some_and(|c| c.has_models), Some(next), back);
    (dialog, [reveal, effects].concat())
}

/// As the TUI: every connection goes on to its models; a Console connection with none stays so
/// the workspace can be fixed.
pub(super) fn finish(d: &Dialog, p: &Provider, has_models: bool, connect: Option<Conn>, back: ReturnTo) -> Transition {
    let toast = vec![Effect::Toast(p.id.clone())];
    if has_models {
        return (with_step(d, p, Step::Models), toast);
    }
    if p.id == CONSOLE
        && let Some(connect) = connect
    {
        return (with_step(d, p, Step::NoModels { back, pending: false, connect }), toast);
    }
    (Dialog { mode: Mode::Provider(Box::new(Provider { closed: true, ..p.clone() })), ..d.clone() }, [toast, vec![Effect::Close]].concat())
}
