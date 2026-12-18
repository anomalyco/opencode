//! What the dialog shows for its step: the frame around it and the body inside.

use opencode_kit::integration::MethodKind;

use super::{AccountAction, CONSOLE, ClaudePhase, Dialog, Step, claude_checking};
use crate::machine::{self as conn, Screen, State as Conn};

/// Which frame the step uses: the searchable list, the models, the accounts, or a provider step.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Frame {
    Picker,
    Custom,
    Models,
    Accounts,
    Provider,
}

pub fn frame(d: &Dialog) -> Frame {
    match &d.mode {
        super::Mode::Picker => Frame::Picker,
        super::Mode::Custom { .. } => Frame::Custom,
        super::Mode::Provider(p) => match &p.step {
            Step::Models => Frame::Models,
            Step::Accounts { .. } => Frame::Accounts,
            _ => Frame::Provider,
        },
    }
}

/// What a provider step's body shows.
#[derive(Clone, Debug, PartialEq)]
pub enum Body {
    Picker,
    Models,
    Accounts { can_add: bool, identity: Option<String> },
    Claude { checking: bool, can_check: bool, timed_out: bool },
    NoModels { pending: bool, refreshing: bool },
    ConsoleSignIn { copied: Option<bool> },
    /// OpenCode's first screen: the account sign-in, with its API key as the way out (`dialog-machine.ts`, `opencode#66850`).
    ConsoleStart { sign_in: usize, api_key: Option<usize> },
    /// OpenCode's API key screen, with a link back to account sign-in (`dialog-machine.ts`, `opencode#66850`).
    ConsoleKey { sign_in: Option<usize> },
    Screen(Screen),
}

pub fn body(d: &Dialog) -> Body {
    let Some(p) = d.provider() else { return Body::Picker };
    match &p.step {
        Step::Models => Body::Models,
        Step::Accounts { action, connect } => {
            let busy = matches!(action, AccountAction::Activating { .. } | AccountAction::Removing { .. });
            let identity = p.accounts.identity.as_deref().filter(|id| !id.is_empty()).map(str::to_owned);
            let can_add = !busy && identity.is_none() && conn::catalog(connect).is_some_and(|c| !c.methods.is_empty());
            Body::Accounts { can_add, identity }
        }
        _ if matches!(p.step.connect(), Some(Conn::Failed(..))) => Body::Screen(Screen::Failed),
        Step::Claude { phase, connect, .. } => Body::Claude {
            checking: claude_checking(phase, connect),
            can_check: !matches!(connect, Conn::Loading { .. }),
            timed_out: matches!(phase, ClaudePhase::TimedOut { .. }),
        },
        Step::NoModels { pending, connect, .. } => Body::NoModels { pending: *pending, refreshing: matches!(connect, Conn::Refreshing(..)) },
        Step::Connect { copied, connect, .. } => {
            let screen = conn::screen(connect);
            // Match `selectBody` (`packages/app/src/providers/connect/dialog-machine.ts:432-439`, `opencode#66850`).
            if p.id == CONSOLE && matches!(screen, Screen::Methods | Screen::Key) {
                let methods = conn::catalog(connect).map(|c| c.methods.as_slice()).unwrap_or_default();
                let sign_in = methods.iter().position(|m| m.kind == MethodKind::Oauth);
                let api_key = methods.iter().position(|m| m.kind == MethodKind::Key);
                if screen == Screen::Key {
                    return Body::ConsoleKey { sign_in };
                }
                if let Some(sign_in) = sign_in {
                    return Body::ConsoleStart { sign_in, api_key };
                }
            }
            if p.id == CONSOLE && screen == Screen::Browser {
                let copied = copied
                    .as_ref()
                    .filter(|(a, _)| conn::authorization(connect).is_some_and(|auth| auth.attempt == *a))
                    .map(|(_, c)| *c);
                return Body::ConsoleSignIn { copied };
            }
            Body::Screen(screen)
        }
    }
}
