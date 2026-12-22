//! Claude Agent's setup step: the check of `claude`, its timeout and the confirming read.

use super::connect::finish;
use super::{ClaudePhase, Dialog, Effect, Event, Provider, ReturnTo, Step, Transition, with_step, wrap};
use crate::machine::{self as conn, Event as ConnEvent, State as Conn};

pub(super) fn claude(d: &Dialog, p: &Provider, back: ReturnTo, phase: &ClaudePhase, connect: &Conn, e: Event) -> Transition {
    let set = |phase: ClaudePhase, effects: Vec<Effect>| (with_step(d, p, Step::Claude { back, phase, connect: connect.clone() }), effects);
    let same = (d.clone(), vec![]);
    match e {
        // Connecting again is what makes the server check `claude` again.
        Event::ClaudeCheck { replacing } => {
            if claude_checking(phase, connect) || matches!(connect, Conn::Loading { .. }) {
                return same;
            }
            let check = d.attempt + 1;
            let (next, effects) = conn::transition(connect, ConnEvent::MethodSelected(0));
            if next == *connect {
                return same;
            }
            let step = Step::Claude { back, phase: ClaudePhase::Starting { check, replacing }, connect: next };
            (Dialog { attempt: check, ..with_step(d, p, step) }, wrap(d.session, &p.id, effects))
        }
        Event::ClaudeStatus { problem, models } => match phase {
            ClaudePhase::Checking { check } | ClaudePhase::TimedOut { check } | ClaudePhase::Confirming { check } => {
                if problem {
                    return set(ClaudePhase::Idle, vec![]);
                }
                // A check that outlives the timeout can still finish.
                if matches!(phase, ClaudePhase::Confirming { .. }) || !models {
                    return same;
                }
                set(ClaudePhase::Confirming { check: *check }, vec![Effect::ClaudeConfirm { session: d.session, check: *check }])
            }
            _ => same,
        },
        Event::ClaudeTimedOut { session, check } if session == d.session && *phase == (ClaudePhase::Checking { check }) => {
            set(ClaudePhase::TimedOut { check }, vec![])
        }
        Event::ClaudeConfirmed { session, check, problem, has_models } if session == d.session && *phase == (ClaudePhase::Confirming { check }) => {
            if problem {
                return set(ClaudePhase::Idle, vec![]);
            }
            let (next, effects) = finish(d, p, has_models, None, ReturnTo::Picker);
            (next, [vec![Effect::Reveal(p.id.clone())], effects].concat())
        }
        _ => same,
    }
}

pub fn claude_checking(phase: &ClaudePhase, connect: &Conn) -> bool {
    matches!(phase, ClaudePhase::Checking { .. } | ClaudePhase::Confirming { .. }) || matches!(connect, Conn::Starting(_) | Conn::Refreshing(..))
}
