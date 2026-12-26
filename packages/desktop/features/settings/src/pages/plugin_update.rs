//! Explicit state machine for checking and installing server plugin package updates in
//! Settings › Extensions (`packages/app/src/settings/providers/plugin-update-machine.ts`,
//! `anomalyco/opencode#64511`, `#64525`, `#64527`).
//!
//! - `findings` holds what checks and updates learned per package target. Because the server
//!   reloads plugins asynchronously after check/update returns, an intermediate `GET /api/plugin`
//!   can still report old `outdated` flags; each finding stays until a settled list read agrees
//!   with it (`#64525`).
//! - Never reads the removed `ready` flag (`#64527`).
//! - Older OpenCode servers (`v2.2.6`, `v2.3.0`) returning `404`/`405`/`501` transition cleanly
//!   to [`State::Unsupported`] with zero error toasts, hiding update controls quietly until the
//!   selected server changes or reconnects.
//! - Nothing ever checks or installs without an explicit user click (`Event::CheckRequested` /
//!   `Event::UpdateRequested`).

use std::collections::HashMap;

use opencode_kit::model::PluginInfo;

/// One package update in flight; `id` distinguishes it from updates on earlier servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunningUpdate {
    pub id: u64,
    pub target: String,
}

/// What a check or update learned about one package; `at` is that operation's monotonic id so an
/// older result never overrides a newer check or update.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Finding {
    pub outdated: bool,
    pub at: u64,
}

/// What the Plugins tab renders for one package plugin row.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RowView {
    pub outdated: bool,
    pub updating: bool,
}

/// Explicit state of plugin update checking/installing for the active Settings server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Idle {
        next_id: u64,
        findings: HashMap<String, Finding>,
        updating: Vec<RunningUpdate>,
    },
    Checking {
        attempt: u64,
        next_id: u64,
        findings: HashMap<String, Finding>,
        updating: Vec<RunningUpdate>,
    },
    /// Server answered `404`/`405`/`501` on `/api/plugin/check` or `/api/plugin/update`.
    /// Update controls stay quietly hidden with no error toast.
    Unsupported {
        next_id: u64,
    },
    Disposed,
}

impl Default for State {
    fn default() -> Self {
        Self::Idle {
            next_id: 0,
            findings: HashMap::new(),
            updating: Vec::new(),
        }
    }
}

/// Inputs to [`step`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    CheckRequested,
    /// `outdated` maps every package target the check covered to whether it has a newer version.
    CheckSucceeded {
        attempt: u64,
        outdated: HashMap<String, bool>,
    },
    CheckFailed {
        attempt: u64,
        message: String,
    },
    /// `/api/plugin/check` returned 404/405/501 on an older server.
    CheckUnsupported {
        attempt: u64,
    },
    UpdateRequested {
        target: String,
    },
    UpdateSucceeded {
        id: u64,
    },
    UpdateFailed {
        id: u64,
        message: String,
    },
    /// `/api/plugin/update` returned 404/405/501 on an older server.
    UpdateUnsupported {
        id: u64,
    },
    /// `GET /api/plugin` loaded again; `outdated` maps every listed package target to its flag.
    ListLoaded {
        outdated: HashMap<String, bool>,
    },
    /// Settings switched to another server (or reconnected to the current one).
    ServerChanged {
        unsupported: bool,
    },
    Disposed,
}

/// Side effects returned by [`step`] for the caller to run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Check { attempt: u64 },
    Update { id: u64, target: String },
    Refresh,
    Failed { message: String },
    MarkServerUnsupported,
}

/// Resets `state` after switching or reconnecting to a server, keeping `Disposed` terminal and
/// preserving `next_id` so eager `extensions::load` / `on_server_reconnected` stay off [`step_impl`].
pub(crate) fn reset_for_server(state: &mut State, unsupported: bool) {
    if matches!(state, State::Disposed) {
        return;
    }
    let next_id = next_id_of(state);
    *state = if unsupported {
        State::Unsupported { next_id }
    } else {
        State::Idle {
            next_id,
            findings: HashMap::new(),
            updating: Vec::new(),
        }
    };
}

/// Pure transition function (`transitionPluginUpdate` in `plugin-update-machine.ts`;
/// delegates through `extensions::split_bridge` on `wasm32`).
pub fn step(state: &mut State, event: Event) -> Vec<Effect> {
    #[cfg(target_arch = "wasm32")]
    {
        super::extensions::split_bridge::plugin_update_step(state, event)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        step_impl(state, event)
    }
}

pub(crate) fn step_impl(state: &mut State, event: Event) -> Vec<Effect> {
    if matches!(state, State::Disposed) {
        return Vec::new();
    }
    match event {
        Event::Disposed => {
            *state = State::Disposed;
            Vec::new()
        }
        Event::ServerChanged { unsupported } => {
            #[cfg(target_arch = "wasm32")]
            super::extensions::split_bridge::reset_plugin_updates(state, unsupported);
            #[cfg(not(target_arch = "wasm32"))]
            reset_for_server(state, unsupported);
            Vec::new()
        }
        Event::ListLoaded { outdated } => {
            let Some((_, findings, _)) = active_mut(state) else { return Vec::new() };
            // Keep a finding until a settled list either drops the target or agrees with its flag.
            findings.retain(|target, finding| {
                outdated
                    .get(target)
                    .is_some_and(|listed| *listed != finding.outdated)
            });
            Vec::new()
        }
        Event::CheckRequested => match state {
            State::Idle { next_id, findings, updating } => {
                let attempt = *next_id;
                let findings = std::mem::take(findings);
                let updating = std::mem::take(updating);
                *state = State::Checking { attempt, next_id: attempt + 1, findings, updating };
                vec![Effect::Check { attempt }]
            }
            State::Checking { .. } | State::Unsupported { .. } | State::Disposed => Vec::new(),
        },
        Event::CheckSucceeded { attempt, outdated } => {
            let Some((next_id, mut findings, updating)) = take_checking(state, attempt) else {
                return Vec::new();
            };
            // An update that started or finished after this check began knows more about its package.
            for (target, is_outdated) in outdated {
                let newer = findings.get(&target).is_some_and(|f| f.at > attempt)
                    || updating.iter().any(|item| item.target == target);
                if !newer {
                    findings.insert(target, Finding { outdated: is_outdated, at: attempt });
                }
            }
            *state = State::Idle { next_id, findings, updating };
            Vec::new()
        }
        Event::CheckFailed { attempt, message } => {
            let Some((next_id, findings, updating)) = take_checking(state, attempt) else {
                return Vec::new();
            };
            *state = State::Idle { next_id, findings, updating };
            vec![Effect::Failed { message }]
        }
        Event::CheckUnsupported { attempt } => {
            let Some((next_id, ..)) = take_checking(state, attempt) else {
                return Vec::new();
            };
            *state = State::Unsupported { next_id };
            vec![Effect::MarkServerUnsupported]
        }
        Event::UpdateRequested { target } => {
            let Some((next_id, _, updating)) = active_mut(state) else {
                return Vec::new();
            };
            if updating.iter().any(|item| item.target == target) {
                return Vec::new();
            }
            let id = *next_id;
            *next_id = id + 1;
            updating.push(RunningUpdate { id, target: target.clone() });
            vec![Effect::Update { id, target }]
        }
        Event::UpdateSucceeded { id } => {
            let Some((_, findings, updating)) = active_mut(state) else {
                return Vec::new();
            };
            let Some(pos) = updating.iter().position(|item| item.id == id) else {
                return Vec::new();
            };
            let running = updating.remove(pos);
            findings.insert(running.target, Finding { outdated: false, at: running.id });
            vec![Effect::Refresh]
        }
        Event::UpdateFailed { id, message } => {
            let Some((_, _, updating)) = active_mut(state) else {
                return Vec::new();
            };
            let Some(pos) = updating.iter().position(|item| item.id == id) else {
                return Vec::new();
            };
            updating.remove(pos);
            vec![Effect::Failed { message }]
        }
        Event::UpdateUnsupported { id } => {
            let Some((next_id, _, updating)) = active_mut(state) else {
                return Vec::new();
            };
            if !updating.iter().any(|item| item.id == id) {
                return Vec::new();
            }
            let next_id = *next_id;
            *state = State::Unsupported { next_id };
            vec![Effect::MarkServerUnsupported]
        }
    }
}

/// What the Plugins tab shows for one package source (`pluginUpdateView`).
pub fn view(state: &State, target: &str, listed_outdated: bool, listed_updating: bool) -> RowView {
    let (findings, updating) = match state {
        State::Idle { findings, updating, .. } | State::Checking { findings, updating, .. } => (findings, updating),
        State::Unsupported { .. } | State::Disposed => return RowView::default(),
    };
    let is_updating = listed_updating || updating.iter().any(|item| item.target == target);
    let is_outdated = findings.get(target).map_or(listed_outdated, |f| f.outdated);
    RowView { outdated: is_outdated, updating: is_updating }
}

pub fn checking(state: &State) -> bool {
    matches!(state, State::Checking { .. })
}

pub fn supported(state: &State) -> bool {
    !matches!(state, State::Unsupported { .. } | State::Disposed)
}

/// Extracts `target -> outdated` flags from a plugin inventory (`packageFlags` in `extensions.tsx`;
/// delegates through `extensions::split_bridge` on `wasm32`).
pub fn package_flags(plugins: &[PluginInfo]) -> HashMap<String, bool> {
    #[cfg(target_arch = "wasm32")]
    {
        super::extensions::split_bridge::package_flags(plugins)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        package_flags_impl(plugins)
    }
}

pub(crate) fn package_flags_impl(plugins: &[PluginInfo]) -> HashMap<String, bool> {
    plugins
        .iter()
        .filter_map(|p| {
            let (target, outdated, _) = p.package_source()?;
            (!target.is_empty()).then(|| (target.to_owned(), outdated))
        })
        .collect()
}

fn next_id_of(state: &State) -> u64 {
    match state {
        State::Idle { next_id, .. } | State::Checking { next_id, .. } | State::Unsupported { next_id } => *next_id,
        State::Disposed => 0,
    }
}

fn active_mut(state: &mut State) -> Option<(&mut u64, &mut HashMap<String, Finding>, &mut Vec<RunningUpdate>)> {
    match state {
        State::Idle { next_id, findings, updating } | State::Checking { next_id, findings, updating, .. } => {
            Some((next_id, findings, updating))
        }
        State::Unsupported { .. } | State::Disposed => None,
    }
}

fn take_checking(state: &mut State, attempt: u64) -> Option<(u64, HashMap<String, Finding>, Vec<RunningUpdate>)> {
    let State::Checking { attempt: cur, next_id, findings, updating } = state else {
        return None;
    };
    if *cur != attempt {
        return None;
    }
    Some((*next_id, std::mem::take(findings), std::mem::take(updating)))
}
