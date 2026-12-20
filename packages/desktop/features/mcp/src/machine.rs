use opencode_kit::integration::{Authorization, McpStatus};
use opencode_kit::servers::ServerKey;

use super::{Detail, Dialog, Mcp, Toggle, ToggleOperation};

/// `McpEvent`, less the mounts, which only tell Desktop when to drop the state.
pub(super) enum Event<'a> {
    /// A row's switch or sign-in button, or the error view's Disable or Try again.
    ToggleRequested { server: ServerKey, dir: &'a str, name: &'a str, enabled: bool, status: Option<&'a McpStatus> },
    ReauthenticateRequested { server: ServerKey, dir: &'a str, name: &'a str, status: Option<&'a McpStatus> },
    SignOutPrompted { server: ServerKey, dir: &'a str, name: &'a str },
    SignOutConfirmed { server: ServerKey, dir: &'a str, name: &'a str, status: Option<&'a McpStatus> },
    /// The server started a browser sign-in; the toggle goes on to refresh the list.
    ToggleAuthorizing { toggle: &'a Toggle, integration: String, auth: Authorization, replace: Vec<String> },
    ToggleSucceeded { toggle: &'a Toggle },
    /// `server`: the refreshed status failed, else a request threw.
    ToggleFailed { toggle: &'a Toggle, error: String, server: bool },
    ToggleTimedOut { toggle: &'a Toggle },
    /// `focus`: opened from the list, so the view takes the keys from the search.
    DetailOpened { name: &'a str, loaded: bool, status: Option<&'a McpStatus>, focus: bool },
    /// Back or Escape in the error view.
    DetailDismissed,
    DetailCopied { error: String },
    /// The open dialog's server list changed.
    ServerSynced { loaded: bool, status: Option<&'a McpStatus> },
}

pub(super) enum Effect {
    RunToggle(Toggle, bool),
    RunReauthenticate(Toggle),
    RunSignOut(Toggle),
    OpenExternal(String),
    OpenSignIn { server: ServerKey, dir: String, name: String, integration: String, auth: Authorization, replace: Vec<String> },
    /// The keys move to the error view, or back to the search.
    Focus { search: bool },
    ToastFailed(String),
    ToastSignedOut(String),
    ToastTimedOut(String),
}

/// `transitionMcp`.
pub(super) fn step(mcp: &mut Mcp, event: Event<'_>) -> Vec<Effect> {
    // A result whose toggle the state no longer holds is stale.
    if let Event::ToggleAuthorizing { toggle, .. } | Event::ToggleSucceeded { toggle } | Event::ToggleFailed { toggle, .. } | Event::ToggleTimedOut { toggle } = &event
        && !mcp.toggles.contains(toggle)
    {
        return vec![];
    }
    match event {
        Event::ToggleRequested { server, dir, name, enabled, status } => {
            // One toggle per server at a time, from its row and its error view alike.
            if mcp.toggles.iter().any(|t| t.server == server && t.dir == dir && t.name == name) || status == Some(&McpStatus::Pending) {
                return vec![];
            }
            let toggle = Toggle { operation: ToggleOperation::Toggle, server, dir: dir.to_owned(), name: name.to_owned(), attempt: mcp.issued.next() };
            mcp.toggles.push(toggle.clone());
            vec![Effect::RunToggle(toggle, enabled)]
        }
        Event::ReauthenticateRequested { server, dir, name, status } => {
            if mcp.toggles.iter().any(|t| t.server == server && t.dir == dir && t.name == name) || status == Some(&McpStatus::Pending) {
                return vec![];
            }
            let toggle = Toggle { operation: ToggleOperation::Reauthenticate, server, dir: dir.to_owned(), name: name.to_owned(), attempt: mcp.issued.next() };
            mcp.toggles.push(toggle.clone());
            vec![Effect::RunReauthenticate(toggle)]
        }
        Event::SignOutPrompted { server, dir, name } => {
            let Some(open) = mcp.open.as_mut().filter(|o| o.server == server && o.dir == dir) else { return vec![] };
            open.detail = Detail::ConfirmSignOut { name: name.to_owned() };
            vec![Effect::Focus { search: false }]
        }
        Event::SignOutConfirmed { server, dir, name, status } => {
            let confirming = mcp.open.as_ref().is_some_and(|o| o.server == server && o.dir == dir && matches!(&o.detail, Detail::ConfirmSignOut { name: current } if current == name));
            if !confirming || mcp.toggles.iter().any(|t| t.server == server && t.dir == dir && t.name == name) || status == Some(&McpStatus::Pending) {
                return vec![];
            }
            let toggle = Toggle { operation: ToggleOperation::SignOut, server, dir: dir.to_owned(), name: name.to_owned(), attempt: mcp.issued.next() };
            mcp.toggles.push(toggle.clone());
            vec![Effect::RunSignOut(toggle)]
        }
        Event::ToggleAuthorizing { toggle, integration, auth, replace } => {
            // The browser takes over from the error view; the toggle still refreshes the list.
            let mut effects = close_shown(mcp, toggle);
            effects.push(Effect::OpenExternal(auth.url.clone()));
            if auth.paste || !replace.is_empty() {
                effects.push(Effect::OpenSignIn { server: toggle.server.clone(), dir: toggle.dir.clone(), name: toggle.name.clone(), integration, auth, replace });
            }
            effects
        }
        Event::ToggleSucceeded { toggle } => {
            mcp.toggles.retain(|t| t != toggle);
            let mut effects = close_shown(mcp, toggle);
            if toggle.operation == ToggleOperation::SignOut {
                effects.push(Effect::ToastSignedOut(toggle.name.clone()));
            }
            effects
        }
        Event::ToggleTimedOut { toggle } => {
            mcp.toggles.retain(|t| t != toggle);
            vec![Effect::ToastTimedOut(toggle.name.clone())]
        }
        Event::ToggleFailed { toggle, error, server } => {
            mcp.toggles.retain(|t| t != toggle);
            // The open error view shows the server's new failure itself.
            if server
                && let Some(Detail::Open { name, error: shown, .. }) = detail_mut(mcp, &toggle.server, &toggle.dir)
                && *name == toggle.name
            {
                *shown = error;
                return vec![];
            }
            vec![Effect::ToastFailed(if server { format!("{}: {error}", toggle.name) } else { error })]
        }
        Event::DetailOpened { name, loaded, status, focus } => {
            let Some(open) = mcp.open.as_mut() else { return vec![] };
            if !loaded {
                open.detail = Detail::Opening { attempt: mcp.issued.next(), name: name.to_owned() };
                return vec![];
            }
            // Only a failed server has an error to show.
            let Some(McpStatus::Failed(error)) = status else {
                open.detail = Detail::Closed;
                return vec![];
            };
            open.detail = Detail::Open { attempt: mcp.issued.next(), name: name.to_owned(), error: error.clone(), copied: None };
            if focus { vec![Effect::Focus { search: false }] } else { vec![] }
        }
        Event::DetailDismissed => {
            let Some(open) = mcp.open.as_mut().filter(|o| matches!(o.detail, Detail::Open { .. } | Detail::ConfirmSignOut { .. })) else { return vec![] };
            open.detail = Detail::Closed;
            vec![Effect::Focus { search: true }]
        }
        Event::DetailCopied { error } => {
            if let Some(Dialog { detail: Detail::Open { copied, .. }, .. }) = mcp.open.as_mut() {
                *copied = Some(error);
            }
            vec![]
        }
        Event::ServerSynced { loaded, status } => {
            let Some(open) = mcp.open.as_mut() else { return vec![] };
            if !loaded {
                return vec![];
            }
            match (&mut open.detail, status) {
                (Detail::Closed, _) => vec![],
                (Detail::Opening { attempt, name }, Some(McpStatus::Failed(error))) => {
                    open.detail = Detail::Open { attempt: *attempt, name: std::mem::take(name), error: error.clone(), copied: None };
                    vec![]
                }
                (Detail::Opening { .. }, _) => {
                    open.detail = Detail::Closed;
                    vec![]
                }
                // A reconnect, a disable or a removal, here or elsewhere, leaves nothing to show.
                (Detail::Open { .. }, None | Some(McpStatus::Connected | McpStatus::Disabled)) => {
                    open.detail = Detail::Closed;
                    vec![Effect::Focus { search: true }]
                }
                // A retry stays open while it connects or asks to sign in, and a new failure
                // replaces the error in place.
                (Detail::Open { error: shown, .. }, Some(McpStatus::Failed(error))) => {
                    shown.clone_from(error);
                    vec![]
                }
                (Detail::ConfirmSignOut { .. }, _) => vec![],
                (Detail::Open { .. }, _) => vec![],
            }
        }
    }
}

/// The error view of `(server, dir)`'s dialog.
fn detail_mut<'a>(mcp: &'a mut Mcp, server: &ServerKey, dir: &str) -> Option<&'a mut Detail> {
    mcp.open.as_mut().filter(|o| o.server == *server && o.dir == dir).map(|o| &mut o.detail)
}

/// The error view of `toggle`'s server closes, and the keys go back to the search.
fn close_shown(mcp: &mut Mcp, toggle: &Toggle) -> Vec<Effect> {
    let Some(d) = detail_mut(mcp, &toggle.server, &toggle.dir) else { return vec![] };
    if !matches!(&*d, Detail::Open { name, .. } | Detail::ConfirmSignOut { name, .. } if *name == toggle.name) {
        return vec![];
    }
    *d = Detail::Closed;
    vec![Effect::Focus { search: true }]
}
