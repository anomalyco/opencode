//! The updater's lifecycle (`gui-plugins/src/updater/machine.ts`): one machine per app process
//! that every window asks to check or install. Callers waiting on a check or an install are
//! listed by waiter id in the phase that will answer them; `issued` and each phase's `attempt`
//! fence platform results, so a stale result never moves the machine.
//!
//! Updates come in Desktop's two modes (`UpdateTarget`): `Restart`, which downloads and stages
//! the release then restarts into it (macOS, Windows), and `External`, a release this install
//! can't put in place by itself, whose download the user opens (`download-required`; Linux, where
//! the AppImage, `.deb` and `.rpm` update by hand).
//!
//! The machine starts in `Starting` while the worker thread finds out whether this build updates
//! at all (Desktop knows that at build time; here it reads the install and its signature, which
//! stays off the UI thread). Checks asked meanwhile run once it's up.

pub type Waiter = u64;
pub type Attempt = u64;

/// What a check found newer than the running build (`machine.ts` `UpdateTarget`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Target {
    /// Already published at the install path; this process still runs the previous image.
    Installed(String),
    /// Download and stage it, then restart into it.
    Restart(String),
    /// Offer its download, at `url`.
    External { version: String, url: String },
}

/// What windows see (`UpdaterState`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum View {
    /// The worker is still finding out whether this build updates.
    Starting,
    /// No updater runs in this build (a development build, a build the release's publisher
    /// didn't sign).
    Disabled,
    Idle,
    Checking,
    Downloading(String),
    UpToDate,
    Installed(String),
    Ready(String),
    /// A newer release to download by hand.
    DownloadRequired(String),
    Installing(String),
    Error(String),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Meta {
    pub current: String,
    /// The last attempt id issued; a result for any other attempt is stale.
    pub issued: Attempt,
    /// The platform can open an external download (`canExternalInstall`).
    pub external: bool,
}

/// A silent check while an external download stays offered (`ExternalRefresh`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalRefresh {
    pub attempt: Attempt,
    pub waiters: Vec<Waiter>,
}

/// A silent check, then maybe a download of a newer release, while a staged update stays
/// installable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Refresh {
    Checking { attempt: Attempt, waiters: Vec<Waiter> },
    Staging { attempt: Attempt, next: String, waiters: Box<[Waiter]> },
}

/// Boxed payload for [`Plan::ExternalChecking`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ExternalCheckingPlan {
    pub url: String,
    pub attempt: Attempt,
    pub waiters: Vec<Waiter>,
}

/// The step an installation is at (`InstallingPlan`). A restart: a last check for a newer
/// release, maybe its download, then the restart handoff; `Quitting` holds once the app quits
/// into the update. An external install: a last check that its download is still current
/// (`ExternalChecking`), then opening it (`Opening`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Checking { attempt: Attempt, waiters: Vec<Waiter> },
    Staging { attempt: Attempt, next: String, waiters: Box<[Waiter]> },
    Restarting { attempt: Attempt },
    Quitting,
    ExternalChecking(Box<ExternalCheckingPlan>),
    Opening { url: String, attempt: Attempt },
}

/// Cold metadata and waiter tail for [`State::Downloading`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadingInfo {
    pub meta: Meta,
    pub waiters: Vec<Waiter>,
}

/// Cold metadata and version tail for [`State::Ready`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadyInfo {
    pub meta: Meta,
    pub version: String,
}

/// Boxed payload for [`State::DownloadRequired`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DownloadRequiredState {
    pub meta: Meta,
    pub version: String,
    pub url: String,
    pub refresh: Option<ExternalRefresh>,
}

/// Cold metadata, version, and install waiters for [`State::Installing`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct InstallingInfo {
    pub meta: Meta,
    pub version: String,
    pub installs: Vec<Waiter>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum State {
    Starting { waiters: Vec<Waiter> },
    Disabled,
    Idle(Meta),
    Checking { meta: Box<Meta>, attempt: Attempt, waiters: Vec<Waiter> },
    Downloading { info: Box<DownloadingInfo>, attempt: Attempt, version: String },
    UpToDate(Meta),
    Installed { meta: Box<Meta>, version: String },
    Ready { info: Box<ReadyInfo>, refresh: Option<Refresh> },
    DownloadRequired(Box<DownloadRequiredState>),
    Installing { info: Box<InstallingInfo>, plan: Plan },
    Error { meta: Box<Meta>, message: String },
    Disposed(View),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Event {
    /// The worker made the platform updater: the running build's version, and the release an
    /// earlier run staged (`ready`), if any, and whether it can open an external download.
    Started { current: String, persisted: Option<String>, external: bool },
    /// This build has no updater.
    Unavailable,
    CheckRequested(Waiter),
    InstallRequested(Waiter),
    WaiterCancelled(Waiter),
    /// The feed's current release when it differs from the running one, `None` when up to date.
    CheckSucceeded(Attempt, Option<Target>),
    CheckFailed(Attempt, String),
    StageSucceeded(Attempt),
    StageFailed(Attempt, String),
    /// In-app staging failed on a platform with a manual download link (Linux): fall back to `DownloadRequired`.
    StageFallback(Attempt, String, String),
    RestartSucceeded(Attempt),
    RestartFailed(Attempt, String),
    /// Install failed and invalidated/removed the staged bundle; leave `Ready` and clear persisted state.
    RestartInvalidated(Attempt, String),
    /// In-app install failed on a platform with a manual download link (Linux): report error and offer download.
    RestartFallback(Attempt, String, String),
    ExternalSucceeded(Attempt),
    ExternalFailed(Attempt, String),
    /// An out-of-process update helper failed to put the staged bundle in place.
    ApplyFailed(String),
    Disposed,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Effect {
    Check(Attempt),
    Stage(Attempt),
    Restart(Attempt),
    /// Open the external download at the URL.
    External(Attempt, String),
    Cancel(Attempt),
    PersistSet(String),
    PersistClear,
    ResolveChecks(Vec<Waiter>, View),
    ResolveInstalls(Vec<Waiter>),
    RejectInstalls(Vec<Waiter>, String),
    Log(bool, String),
}

pub type Transition = (State, Vec<Effect>);

/// The starting state, until the worker says whether this build updates.
pub fn init() -> State {
    State::Starting { waiters: Vec::new() }
}

fn ready_state(meta: Meta, version: String, refresh: Option<Refresh>) -> State {
    State::Ready { info: Box::new(ReadyInfo { meta, version }), refresh }
}

fn download_required_state(meta: Meta, version: String, url: String, refresh: Option<ExternalRefresh>) -> State {
    State::DownloadRequired(Box::new(DownloadRequiredState { meta, version, url, refresh }))
}

fn installing_state(meta: Meta, version: String, plan: Plan, installs: Vec<Waiter>) -> State {
    State::Installing { info: Box::new(InstallingInfo { meta, version, installs }), plan }
}

pub fn view(state: &State) -> View {
    match state {
        State::Starting { .. } => View::Starting,
        State::Disabled => View::Disabled,
        State::Idle(_) => View::Idle,
        State::Checking { .. } => View::Checking,
        State::Downloading { version, .. } => View::Downloading(version.clone()),
        State::UpToDate(_) => View::UpToDate,
        State::Installed { version, .. } => View::Installed(version.clone()),
        State::Ready { info, .. } => View::Ready(info.version.clone()),
        State::DownloadRequired(d) => View::DownloadRequired(d.version.clone()),
        State::Installing { info, .. } => View::Installing(info.version.clone()),
        State::Error { message, .. } => View::Error(message.clone()),
        State::Disposed(last) => last.clone(),
    }
}

pub fn transition(state: &State, event: Event) -> Transition {
    if let State::Disposed(_) = state {
        return after_dispose(state, event);
    }
    if event == Event::Disposed {
        return dispose(state);
    }
    if let Event::ApplyFailed(message) = event {
        return match state {
            State::Idle(meta) => (State::Error { meta: Box::new(meta.clone()), message }, Vec::new()),
            _ => (state.clone(), Vec::new()),
        };
    }
    if let State::Starting { waiters } = state {
        return starting(waiters, event);
    }
    if *state == State::Disabled {
        return match event {
            Event::CheckRequested(w) => with_checks(state.clone(), vec![w], Vec::new()),
            Event::InstallRequested(w) => (state.clone(), vec![Effect::RejectInstalls(vec![w], NOT_READY.into())]),
            _ => (state.clone(), Vec::new()),
        };
    }
    match event {
        Event::CheckRequested(w) => check_requested(state, w),
        Event::InstallRequested(w) => install_requested(state, w),
        Event::WaiterCancelled(w) => waiter_cancelled(state, w),
        settled => {
            if attempt_of(&settled) != active_attempt(state) {
                return (state.clone(), Vec::new());
            }
            settle(state, settled)
        }
    }
}

const NOT_READY: &str = "Update is not ready to install";
const STOPPED: &str = "Updater stopped";
const EXTERNAL_UNAVAILABLE: &str = "External installer is unavailable";

// A persisted release the running build is was installed, so it's forgotten. Checks asked while
// starting run now.
fn starting(waiters: &[Waiter], event: Event) -> Transition {
    match event {
        Event::Started { current, persisted, external } => {
            let mut effects = if persisted.as_deref() == Some(current.as_str()) { vec![Effect::PersistClear] } else { Vec::new() };
            let idle = State::Idle(Meta { current, issued: 0, external });
            if waiters.is_empty() {
                return (idle, effects);
            }
            let (meta, attempt) = issue(&idle);
            effects.push(Effect::Check(attempt));
            (State::Checking { meta: Box::new(meta), attempt, waiters: waiters.to_vec() }, effects)
        }
        Event::Unavailable => with_checks(State::Disabled, waiters.to_vec(), Vec::new()),
        Event::CheckRequested(w) => (State::Starting { waiters: plus(waiters, w) }, Vec::new()),
        Event::InstallRequested(w) => (State::Starting { waiters: waiters.to_vec() }, vec![Effect::RejectInstalls(vec![w], NOT_READY.into())]),
        Event::WaiterCancelled(w) => (State::Starting { waiters: waiters.iter().copied().filter(|x| *x != w).collect() }, Vec::new()),
        _ => (State::Starting { waiters: waiters.to_vec() }, Vec::new()),
    }
}

fn after_dispose(state: &State, event: Event) -> Transition {
    match event {
        Event::CheckRequested(w) => with_checks(state.clone(), vec![w], Vec::new()),
        Event::InstallRequested(w) => (state.clone(), vec![Effect::RejectInstalls(vec![w], STOPPED.into())]),
        _ => (state.clone(), Vec::new()),
    }
}

// Platform work still running is cancelled and every caller hears now. The restart handoff
// is left to finish.
fn dispose(state: &State) -> Transition {
    let last = view(state);
    let mut effects = Vec::new();
    if let Some(attempt) = active_attempt(state)
        && !matches!(state, State::Installing { plan: Plan::Restarting { .. }, .. })
    {
        effects.push(Effect::Cancel(attempt));
    }
    if let State::Installing { info, .. } = state
        && !info.installs.is_empty()
    {
        effects.push(Effect::RejectInstalls(info.installs.clone(), STOPPED.into()));
    }
    with_checks(State::Disposed(last), check_waiters(state), effects)
}

fn meta(state: &State) -> Meta {
    match state {
        State::Idle(m) | State::UpToDate(m) => m.clone(),
        State::Installed { meta, .. } | State::Checking { meta, .. } | State::Error { meta, .. } => (**meta).clone(),
        State::Downloading { info, .. } => info.meta.clone(),
        State::Ready { info, .. } => info.meta.clone(),
        State::DownloadRequired(d) => d.meta.clone(),
        State::Installing { info, .. } => info.meta.clone(),
        State::Starting { .. } | State::Disabled | State::Disposed(_) => Meta { current: String::new(), issued: 0, external: false },
    }
}

fn issue(state: &State) -> (Meta, Attempt) {
    let mut m = meta(state);
    m.issued += 1;
    let attempt = m.issued;
    (m, attempt)
}

fn check_requested(state: &State, w: Waiter) -> Transition {
    match state {
        State::Idle(_) | State::UpToDate(_) | State::Installed { .. } | State::Error { .. } => {
            let (meta, attempt) = issue(state);
            (State::Checking { meta: Box::new(meta), attempt, waiters: vec![w] }, vec![Effect::Check(attempt)])
        }
        State::Checking { meta, attempt, waiters } => (State::Checking { meta: meta.clone(), attempt: *attempt, waiters: plus(waiters, w) }, Vec::new()),
        State::Downloading { info, attempt, version } => (
            State::Downloading { info: Box::new(DownloadingInfo { meta: info.meta.clone(), waiters: plus(&info.waiters, w) }), attempt: *attempt, version: version.clone() },
            Vec::new(),
        ),
        // A staged update stays on screen while a silent check runs; later checks join it.
        State::Ready { info, refresh: Some(refresh) } => {
            let refresh = match refresh {
                Refresh::Checking { attempt, waiters } => Refresh::Checking { attempt: *attempt, waiters: plus(waiters, w) },
                Refresh::Staging { attempt, next, waiters } => Refresh::Staging { attempt: *attempt, next: next.clone(), waiters: plus(waiters, w).into_boxed_slice() },
            };
            (ready_state(info.meta.clone(), info.version.clone(), Some(refresh)), Vec::new())
        }
        State::Ready { info, refresh: None } => {
            let (meta, attempt) = issue(state);
            (ready_state(meta, info.version.clone(), Some(Refresh::Checking { attempt, waiters: vec![w] })), vec![Effect::Check(attempt)])
        }
        // An offered download stays on screen too.
        State::DownloadRequired(d) => match &d.refresh {
            Some(r) => {
                let refresh = ExternalRefresh { attempt: r.attempt, waiters: plus(&r.waiters, w) };
                (download_required_state(d.meta.clone(), d.version.clone(), d.url.clone(), Some(refresh)), Vec::new())
            }
            None => {
                let (meta, attempt) = issue(state);
                let refresh = ExternalRefresh { attempt, waiters: vec![w] };
                (download_required_state(meta, d.version.clone(), d.url.clone(), Some(refresh)), vec![Effect::Check(attempt)])
            }
        },
        // An installation is underway: report it without checking again.
        _ => with_checks(state.clone(), vec![w], Vec::new()),
    }
}

// The installation claims the updater in the same event, so a check that starts meanwhile never
// runs a second platform check. A silent check or download already running becomes its own.
fn install_requested(state: &State, w: Waiter) -> Transition {
    match state {
        // The app already quits into the update and nothing settles this step again.
        State::Installing { plan: Plan::Quitting, .. } => (state.clone(), vec![Effect::ResolveInstalls(vec![w])]),
        State::Installing { info, plan } => (installing_state(info.meta.clone(), info.version.clone(), plan.clone(), plus(&info.installs, w)), Vec::new()),
        State::Ready { info, refresh: Some(refresh) } => {
            let plan = match refresh.clone() {
                Refresh::Checking { attempt, waiters } => Plan::Checking { attempt, waiters },
                Refresh::Staging { attempt, next, waiters } => Plan::Staging { attempt, next, waiters },
            };
            (installing_state(info.meta.clone(), info.version.clone(), plan, vec![w]), Vec::new())
        }
        // A verified update is already staged and ready: hand off immediately instead of blocking
        // the user's click on a synchronous HTTP feed round-trip (periodic and manual checks keep
        // the staged release fresh in the background).
        State::Ready { info, refresh: None } => {
            let (meta, attempt) = issue(state);
            (installing_state(meta, info.version.clone(), Plan::Restarting { attempt }, vec![w]), vec![Effect::Restart(attempt)])
        }
        State::DownloadRequired(d) if !d.meta.external => (state.clone(), vec![Effect::RejectInstalls(vec![w], EXTERNAL_UNAVAILABLE.into())]),
        // A silent check already running becomes the install's last check.
        State::DownloadRequired(d) => match &d.refresh {
            Some(r) => {
                let plan = Plan::ExternalChecking(Box::new(ExternalCheckingPlan { url: d.url.clone(), attempt: r.attempt, waiters: r.waiters.clone() }));
                (installing_state(d.meta.clone(), d.version.clone(), plan, vec![w]), Vec::new())
            }
            None => {
                let (meta, attempt) = issue(state);
                let plan = Plan::ExternalChecking(Box::new(ExternalCheckingPlan { url: d.url.clone(), attempt, waiters: Vec::new() }));
                (installing_state(meta, d.version.clone(), plan, vec![w]), vec![Effect::Check(attempt)])
            }
        },
        _ => (state.clone(), vec![Effect::RejectInstalls(vec![w], NOT_READY.into())]),
    }
}

// A caller that stops waiting leaves the shared work running for everyone else.
fn waiter_cancelled(state: &State, w: Waiter) -> Transition {
    let mut next = state.clone();
    match &mut next {
        State::Checking { waiters, .. } => waiters.retain(|x| *x != w),
        State::Downloading { info, .. } => info.waiters.retain(|x| *x != w),
        State::Ready { refresh: Some(Refresh::Checking { waiters, .. }), .. } => waiters.retain(|x| *x != w),
        State::Ready { refresh: Some(Refresh::Staging { waiters, .. }), .. } => {
            *waiters = waiters.iter().copied().filter(|x| *x != w).collect();
        }
        State::DownloadRequired(d) => {
            if let Some(r) = &mut d.refresh {
                r.waiters.retain(|x| *x != w);
            }
        }
        State::Installing { info, plan } => {
            info.installs.retain(|x| *x != w);
            match plan {
                Plan::Checking { waiters, .. } => waiters.retain(|x| *x != w),
                Plan::Staging { waiters, .. } => *waiters = waiters.iter().copied().filter(|x| *x != w).collect(),
                Plan::ExternalChecking(p) => p.waiters.retain(|x| *x != w),
                Plan::Restarting { .. } | Plan::Quitting | Plan::Opening { .. } => {}
            }
        }
        _ => {}
    }
    (next, Vec::new())
}

fn settle(state: &State, event: Event) -> Transition {
    match state {
        State::Checking { meta, waiters, .. } => match event {
            Event::CheckSucceeded(_, target) => discovered(state, target, waiters.clone()),
            Event::CheckFailed(_, message) => with_checks(State::Error { meta: meta.clone(), message }, waiters.clone(), Vec::new()),
            _ => (state.clone(), Vec::new()),
        },
        State::Downloading { info, version, .. } => match event {
            Event::StageSucceeded(_) => with_checks(ready_state(info.meta.clone(), version.clone(), None), info.waiters.clone(), vec![Effect::PersistSet(version.clone())]),
            Event::StageFallback(_, url, message) => with_checks(
                download_required_state(info.meta.clone(), version.clone(), url, None),
                info.waiters.clone(),
                vec![Effect::PersistClear, Effect::Log(true, format!("staging failed, falling back to download link: {message}"))],
            ),
            Event::StageFailed(_, message) => with_checks(State::Error { meta: Box::new(info.meta.clone()), message }, info.waiters.clone(), Vec::new()),
            _ => (state.clone(), Vec::new()),
        },
        State::Ready { info, refresh: Some(refresh) } => refresh_settled(&info.meta, &info.version, refresh, state, event),
        State::DownloadRequired(d) => {
            let Some(r) = &d.refresh else { return (state.clone(), Vec::new()) };
            match event {
                Event::CheckSucceeded(_, target) => discovered(state, target, r.waiters.clone()),
                Event::CheckFailed(_, message) => {
                    let offered = download_required_state(d.meta.clone(), d.version.clone(), d.url.clone(), None);
                    with_checks(offered, r.waiters.clone(), vec![external_refresh_failed(&message)])
                }
                _ => (state.clone(), Vec::new()),
            }
        }
        State::Installing { info, plan: plan @ (Plan::ExternalChecking(_) | Plan::Opening { .. }) } => external_settled(&info.meta, &info.version, plan, &info.installs, state, event),
        State::Installing { info, plan } => restart_settled(&info.meta, &info.version, plan, &info.installs, state, event),
        _ => (state.clone(), Vec::new()),
    }
}

fn refresh_settled(meta: &Meta, version: &str, refresh: &Refresh, state: &State, event: Event) -> Transition {
    let ready = ready_state(meta.clone(), version.to_owned(), None);
    match (refresh, event) {
        (Refresh::Checking { waiters, .. }, Event::CheckSucceeded(_, target)) => {
            if keeps_staged(version, target.as_ref()) {
                return with_checks(ready, waiters.clone(), Vec::new());
            }
            let Some(Target::Restart(next)) = target else { return discovered(state, target, waiters.clone()) };
            let (meta, attempt) = issue(state);
            (ready_state(meta, version.to_owned(), Some(Refresh::Staging { attempt, next, waiters: waiters.clone().into_boxed_slice() })), vec![Effect::Stage(attempt)])
        }
        (Refresh::Staging { next, waiters, .. }, Event::StageSucceeded(_)) => {
            with_checks(ready_state(meta.clone(), next.clone(), None), waiters.to_vec(), vec![Effect::PersistSet(next.clone())])
        }
        (Refresh::Checking { waiters, .. }, Event::CheckFailed(_, message) | Event::StageFailed(_, message)) => {
            with_checks(ready, waiters.clone(), vec![staged_refresh_failed(version, &message)])
        }
        (
            Refresh::Staging { waiters, .. },
            Event::CheckFailed(_, message) | Event::StageFailed(_, message) | Event::StageFallback(_, _, message),
        ) => {
            with_checks(ready, waiters.to_vec(), vec![staged_refresh_failed(version, &message)])
        }
        _ => (state.clone(), Vec::new()),
    }
}

// The installation hands off only for a release it keeps or has just staged.
fn restart_settled(meta: &Meta, version: &str, plan: &Plan, installs: &[Waiter], state: &State, event: Event) -> Transition {
    match (plan, event) {
        (Plan::Checking { waiters, .. }, Event::CheckSucceeded(_, target)) => {
            if keeps_staged(version, target.as_ref()) {
                return restart(state, version, waiters.clone(), Vec::new());
            }
            // A check that finds an external download instead cancels the restart, so the app
            // never quits into a superseded staged update.
            let next = match target {
                Some(Target::Restart(next)) => next,
                external => {
                    let (next, mut effects) = discovered(state, external, waiters.clone());
                    effects.push(Effect::ResolveInstalls(installs.to_vec()));
                    return (next, effects);
                }
            };
            let (meta, attempt) = issue(state);
            let plan = Plan::Staging { attempt, next, waiters: waiters.clone().into_boxed_slice() };
            (installing_state(meta, version.to_owned(), plan, installs.to_vec()), vec![Effect::Stage(attempt)])
        }
        // The staged release still installs when the last-minute check or download fails.
        (Plan::Checking { waiters, .. }, Event::CheckFailed(_, message)) => {
            restart(state, version, waiters.clone(), vec![staged_refresh_failed(version, &message)])
        }
        (Plan::Staging { waiters, .. }, Event::StageFailed(_, message) | Event::StageFallback(_, _, message)) => {
            restart(state, version, waiters.to_vec(), vec![staged_refresh_failed(version, &message)])
        }
        (Plan::Staging { next, waiters, .. }, Event::StageSucceeded(_)) => restart(state, next, waiters.to_vec(), vec![Effect::PersistSet(next.clone())]),
        (Plan::Restarting { .. }, Event::RestartSucceeded(_)) => {
            (installing_state(meta.clone(), version.to_owned(), Plan::Quitting, Vec::new()), vec![Effect::ResolveInstalls(installs.to_vec())])
        }
        // The app keeps running, so the user can retry (or download manually on Linux).
        (Plan::Restarting { .. }, Event::RestartFallback(_, url, message)) => (
            download_required_state(meta.clone(), version.to_owned(), url, None),
            vec![
                Effect::PersistClear,
                Effect::Log(true, format!("install failed, falling back to download link: {message}")),
                Effect::RejectInstalls(installs.to_vec(), message),
            ],
        ),
        (Plan::Restarting { .. }, Event::RestartInvalidated(_, message)) => (
            State::Error { meta: Box::new(meta.clone()), message: message.clone() },
            vec![Effect::PersistClear, Effect::RejectInstalls(installs.to_vec(), message)],
        ),
        (Plan::Restarting { .. }, Event::RestartFailed(_, message)) => {
            (ready_state(meta.clone(), version.to_owned(), None), vec![Effect::RejectInstalls(installs.to_vec(), message)])
        }
        _ => (state.clone(), Vec::new()),
    }
}

// The external installer opens the current download only. Once it opened, or failed to, the
// download stays offered: the app keeps running, so the user can open it again.
fn external_settled(meta: &Meta, version: &str, plan: &Plan, installs: &[Waiter], state: &State, event: Event) -> Transition {
    let offered = |version: &str, url: &str| download_required_state(meta.clone(), version.to_owned(), url.to_owned(), None);
    match (plan, event) {
        (Plan::ExternalChecking(p), Event::CheckSucceeded(_, Some(Target::External { version, url }))) => open(state, &version, &url, p.waiters.clone(), Vec::new()),
        (Plan::ExternalChecking(p), Event::CheckSucceeded(_, target)) => {
            let (next, mut effects) = discovered(state, target, p.waiters.clone());
            effects.push(Effect::RejectInstalls(installs.to_vec(), EXTERNAL_UNAVAILABLE.into()));
            (next, effects)
        }
        (Plan::ExternalChecking(p), Event::CheckFailed(_, message)) => open(state, version, &p.url, p.waiters.clone(), vec![external_refresh_failed(&message)]),
        (Plan::Opening { url, .. }, Event::ExternalSucceeded(_)) => (offered(version, url), vec![Effect::ResolveInstalls(installs.to_vec())]),
        (Plan::Opening { url, .. }, Event::ExternalFailed(_, message)) => (offered(version, url), vec![Effect::RejectInstalls(installs.to_vec(), message)]),
        _ => (state.clone(), Vec::new()),
    }
}

// What a fresh check found when no staged update is kept.
fn discovered(state: &State, target: Option<Target>, waiters: Vec<Waiter>) -> Transition {
    let m = meta(state);
    match target {
        Some(Target::Installed(version)) => with_checks(State::Installed { meta: Box::new(m), version }, waiters, vec![Effect::PersistClear]),
        // The engine already decided this is another build (by its SHA-256 when known), so a
        // release with the running version's text still installs (`release:docs/protocol.md`,
        // "Client rules" 4).
        Some(Target::Restart(version)) => {
            let (meta, attempt) = issue(state);
            (State::Downloading { info: Box::new(DownloadingInfo { meta, waiters }), attempt, version }, vec![Effect::Stage(attempt)])
        }
        Some(Target::External { version, url }) => with_checks(download_required_state(m, version, url, None), waiters, vec![Effect::PersistClear]),
        _ => with_checks(State::UpToDate(m), waiters, vec![Effect::PersistClear]),
    }
}

fn open(state: &State, version: &str, url: &str, waiters: Vec<Waiter>, mut effects: Vec<Effect>) -> Transition {
    let (meta, attempt) = issue(state);
    let installs = match state {
        State::Installing { info, .. } => info.installs.clone(),
        _ => Vec::new(),
    };
    effects.push(Effect::External(attempt, url.to_owned()));
    with_checks(installing_state(meta, version.to_owned(), Plan::Opening { url: url.to_owned(), attempt }, installs), waiters, effects)
}

fn restart(state: &State, version: &str, waiters: Vec<Waiter>, mut effects: Vec<Effect>) -> Transition {
    let (meta, attempt) = issue(state);
    let installs = match state {
        State::Installing { info, .. } => info.installs.clone(),
        _ => Vec::new(),
    };
    effects.push(Effect::Restart(attempt));
    with_checks(installing_state(meta, version.to_owned(), Plan::Restarting { attempt }, installs), waiters, effects)
}

fn keeps_staged(staged: &str, target: Option<&Target>) -> bool {
    match target {
        None => true,
        Some(Target::Restart(t)) => t == staged,
        Some(Target::External { .. } | Target::Installed(_)) => false,
    }
}

fn attempt_of(event: &Event) -> Option<Attempt> {
    match event {
        Event::CheckSucceeded(a, _)
        | Event::CheckFailed(a, _)
        | Event::StageSucceeded(a)
        | Event::StageFailed(a, _)
        | Event::StageFallback(a, _, _)
        | Event::RestartSucceeded(a)
        | Event::RestartFailed(a, _)
        | Event::RestartInvalidated(a, _)
        | Event::RestartFallback(a, _, _)
        | Event::ExternalSucceeded(a)
        | Event::ExternalFailed(a, _) => Some(*a),
        _ => None,
    }
}

fn active_attempt(state: &State) -> Option<Attempt> {
    match state {
        State::Checking { attempt, .. } | State::Downloading { attempt, .. } => Some(*attempt),
        State::Ready { refresh: Some(Refresh::Checking { attempt, .. } | Refresh::Staging { attempt, .. }), .. } => Some(*attempt),
        State::DownloadRequired(d) => d.refresh.as_ref().map(|r| r.attempt),
        State::Installing {
            plan: Plan::Checking { attempt, .. } | Plan::Staging { attempt, .. } | Plan::Restarting { attempt } | Plan::Opening { attempt, .. },
            ..
        } => Some(*attempt),
        State::Installing { plan: Plan::ExternalChecking(p), .. } => Some(p.attempt),
        _ => None,
    }
}

/// The callers waiting on the check `state` runs (a plain check, a silent refresh or an
/// installation's last check, and the download each may start).
pub fn check_waiters(state: &State) -> Vec<Waiter> {
    match state {
        State::Starting { waiters } | State::Checking { waiters, .. } => waiters.clone(),
        State::Downloading { info, .. } => info.waiters.clone(),
        State::Ready { refresh: Some(Refresh::Checking { waiters, .. }), .. } => waiters.clone(),
        State::Ready { refresh: Some(Refresh::Staging { waiters, .. }), .. } => waiters.to_vec(),
        State::DownloadRequired(d) => d.refresh.as_ref().map_or_else(Vec::new, |r| r.waiters.clone()),
        State::Installing { plan: Plan::Checking { waiters, .. }, .. } => waiters.clone(),
        State::Installing { plan: Plan::Staging { waiters, .. }, .. } => waiters.to_vec(),
        State::Installing { plan: Plan::ExternalChecking(p), .. } => p.waiters.clone(),
        _ => Vec::new(),
    }
}

fn staged_refresh_failed(staged: &str, message: &str) -> Effect {
    Effect::Log(true, format!("updater refresh failed, keeping staged update {staged}: {message}"))
}

fn external_refresh_failed(message: &str) -> Effect {
    Effect::Log(true, format!("external updater refresh failed, keeping download available: {message}"))
}

fn plus(waiters: &[Waiter], w: Waiter) -> Vec<Waiter> {
    let mut out = waiters.to_vec();
    out.push(w);
    out
}

// Answers `waiters` with what the next state shows, after the transition's other effects.
fn with_checks(state: State, waiters: Vec<Waiter>, mut effects: Vec<Effect>) -> Transition {
    if !waiters.is_empty() {
        effects.push(Effect::ResolveChecks(waiters, view(&state)));
    }
    (state, effects)
}

#[cfg(target_pointer_width = "64")]
const _: () = {
    assert!(std::mem::size_of::<Refresh>() <= 56);
    assert!(std::mem::size_of::<Plan>() <= 56);
    assert!(std::mem::size_of::<State>() <= 72);
    assert!(std::mem::size_of::<View>() <= 32);
    assert!(std::mem::size_of::<Event>() <= 72);
};
