//! The connect dialog's steps around one integration's sign-in (Desktop's
//! `providers/connect/dialog-machine.ts`): the searchable list, a connected integration's
//! accounts, the sign-in, Claude Agent's setup, a Console workspace with no models, and the
//! models to start with once connected. `session` changes whenever the provider does, so a
//! result for a provider the dialog left is stale.

mod accounts;
mod claude;
mod connect;
mod view;

use self::accounts::account;
use self::claude::claude;
use opencode_kit::integration::CustomProviderInput;

use self::connect::{connect_transition, finish, models};
use crate::custom::{self, Effect as CustomEffect, Event as CustomEvent, Step as CustomStep, Submit as CustomSubmit};
use crate::machine::{self as conn, Effect as ConnEffect, Event as ConnEvent, State as Conn};

pub use self::claude::claude_checking;
pub use self::view::{Body, Frame, body, frame};

/// The OpenCode Console account is the `opencode` integration.
pub const CONSOLE: &str = "opencode";
pub const CLAUDE: &str = "claude-agent";
/// `claude` gets 30 s to start and 30 more to read each model's context size.
pub const CLAUDE_CHECK_TIMEOUT_S: f64 = 65.0;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReturnTo {
    Picker,
    Accounts,
}

#[derive(Clone, Debug, PartialEq)]
pub enum AccountAction {
    Idle,
    Confirming(String),
    Renaming(String),
    Activating { attempt: u32, account: String },
    Removing { attempt: u32, account: String, last: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub enum ClaudePhase {
    Idle,
    /// The connect request is out; `replacing` names the accounts it replaces once saved.
    Starting { check: u32, replacing: Vec<String> },
    Checking { check: u32 },
    /// Models showed; the integration is read again before they count as a working login.
    Confirming { check: u32 },
    TimedOut { check: u32 },
}

#[derive(Clone, Debug, PartialEq)]
pub enum Step {
    Accounts { action: AccountAction, connect: Conn },
    Connect { back: ReturnTo, copied: Option<(String, bool)>, connect: Conn },
    Claude { back: ReturnTo, phase: ClaudePhase, connect: Conn },
    /// A Console workspace with no models yet; `pending` when its providers hadn't loaded.
    NoModels { back: ReturnTo, pending: bool, connect: Conn },
    Models,
}

impl Step {
    pub fn connect(&self) -> Option<&Conn> {
        match self {
            Self::Accounts { connect, .. } | Self::Connect { connect, .. } | Self::Claude { connect, .. } | Self::NoModels { connect, .. } => Some(connect),
            Self::Models => None,
        }
    }

    fn with_connect(&self, c: Conn) -> Step {
        match self.clone() {
            Self::Accounts { action, .. } => Self::Accounts { action, connect: c },
            Self::Connect { back, copied, .. } => Self::Connect { back, copied, connect: c },
            Self::Claude { back, phase, .. } => Self::Claude { back, phase, connect: c },
            Self::NoModels { back, pending, .. } => Self::NoModels { back, pending, connect: c },
            Self::Models => Self::Models,
        }
    }

    fn back(&self) -> ReturnTo {
        match self {
            Self::Connect { back, .. } | Self::Claude { back, .. } | Self::NoModels { back, .. } => *back,
            _ => ReturnTo::Picker,
        }
    }
}

/// What the server lists for the integration, the active account first.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Accounts {
    pub count: usize,
    pub active: Option<String>,
    /// The active account needs a fresh sign-in (for Claude Agent: the latest check of `claude`).
    pub problem: bool,
    /// The identity whose sign-in this is. An identity has one account, so there is no other to add.
    pub identity: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Provider {
    pub id: String,
    pub accounts: Accounts,
    pub step: Step,
    /// Closing: the last step stays while it goes, and takes no input.
    pub closed: bool,
}

/// Which top-level surface the Connect dialog is showing.
#[derive(Clone, Debug, Default, PartialEq)]
pub enum Mode {
    #[default]
    Picker,
    Custom { step: CustomStep, submit: CustomSubmit },
    Provider(Box<Provider>),
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct Dialog {
    pub session: u32,
    pub attempt: u32,
    /// Opened for one provider, with no way back to the list.
    pub standalone: bool,
    /// The user picked a model to start with.
    pub completed: bool,
    /// OpenAI connected through ChatGPT token sharing, so the plan's welcome follows the close.
    pub chatgpt_welcome: bool,
    /// The list narrowed to this provider's own sign-in and the providers listed under it; a
    /// provider picked from it goes back to it (`dialog-machine.ts` `group`, `opencode#70138`).
    pub group: Option<String>,
    pub mode: Mode,
}

impl Dialog {
    pub fn provider(&self) -> Option<&Provider> {
        match &self.mode {
            Mode::Provider(p) => Some(p),
            _ => None,
        }
    }

    pub fn custom(&self) -> Option<&CustomSubmit> {
        match &self.mode {
            Mode::Custom { submit, .. } => Some(submit),
            _ => None,
        }
    }

    pub fn custom_step(&self) -> Option<CustomStep> {
        match &self.mode {
            Mode::Custom { step, .. } => Some(*step),
            _ => None,
        }
    }

    pub fn is_picker(&self) -> bool {
        matches!(self.mode, Mode::Picker)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    Selected { provider: String, from_picker: bool, accounts: Accounts },
    GroupSelected(String),
    Input(ConnEvent),
    Result { session: u32, provider: String, event: ConnEvent, catalog: Option<Snapshot> },
    AccountsSynced(Accounts),
    AccountAdd,
    RenameStarted(String),
    RenameClosed,
    RemovePrompted(String),
    RemoveCancelled,
    RemoveConfirmed(String),
    /// Removes an account straight from its options menu, with no confirmation.
    RemoveRequested(String),
    AccountSettled { session: u32, attempt: u32 },
    ActivateRequested(String),
    ClaudeCheck { replacing: Vec<String> },
    ClaudeStatus { problem: bool, models: bool },
    ClaudeTimedOut { session: u32, check: u32 },
    ClaudeConfirmed { session: u32, check: u32, problem: bool, has_models: bool },
    LinkCopied { session: u32, attempt_id: String, copied: bool },
    CustomOpened,
    CustomStep(CustomStep),
    CustomSubmitted(Box<CustomProviderInput>),
    CustomSaveResult { session: u32, attempt: u32, result: Result<(), String> },
    CustomModelsLoaded { session: u32, attempt: u32 },
    CustomTimedOut { session: u32, attempt: u32 },
    ModelConfirmed(String),
    Navigate(BackTarget),
    Disposed,
}

/// Model (and optional effort/reasoning variant) applied right after sign-in (`ModelChoice`, `opencode#67447`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ModelChoice {
    pub key: String,
    pub variant: Option<String>,
}

/// The catalogs after a refresh: whether the Console's workspace providers were still loading,
/// whether the connection offers any models, and an optional preset model to apply immediately.
#[derive(Clone, Debug, PartialEq)]
pub struct Snapshot {
    pub pending: bool,
    pub has_models: bool,
    pub sign_in_model: Option<ModelChoice>,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    Connect { session: u32, provider: String, effect: Box<ConnEffect> },
    AccountActivate { session: u32, attempt: u32, provider: String, account: String },
    AccountRemove { session: u32, attempt: u32, provider: String, account: String, last: bool },
    ClaudeReplace(Vec<String>),
    ClaudeTimer { session: u32, check: u32 },
    ClaudeConfirm { session: u32, check: u32 },
    CustomSave { session: u32, attempt: u32, input: Box<CustomProviderInput> },
    CustomTimer { session: u32, attempt: u32 },
    Sync,
    /// Shows every model the connection offers in the model list.
    Reveal(String),
    Connected(String),
    Toast(String),
    /// Runs the composer, or a new session, with the model `provider:id` and optional variant.
    Apply { key: String, variant: Option<String> },
    Close,
}

pub type Transition = (Dialog, Vec<Effect>);

fn wrap(session: u32, provider: &str, effects: Vec<ConnEffect>) -> Vec<Effect> {
    effects
        .into_iter()
        .filter(|e| !matches!(e, ConnEffect::Complete { .. }))
        .map(|effect| Effect::Connect { session, provider: provider.to_owned(), effect: Box::new(effect) })
        .collect()
}

pub fn transition(d: &Dialog, event: Event) -> Transition {
    let same = |effects| (d.clone(), effects);
    if let Event::Result { session, provider, event, .. } = &event
        && !current(d, *session)
    {
        let (_, effects) = conn::transition(&Conn::Disposed, event.clone());
        return same(wrap(*session, provider, effects));
    }
    if let Event::CustomSaveResult { session, result, .. } = &event
        && (!matches!(d.mode, Mode::Custom { .. }) || d.session != *session)
    {
        return same(if result.is_ok() { vec![Effect::Sync] } else { vec![] });
    }
    if event == Event::Disposed {
        let effects = d.provider().map(|p| leave(d.session, p)).unwrap_or_default();
        return (Dialog { mode: Mode::Picker, ..d.clone() }, effects);
    }
    if d.provider().is_some_and(|p| p.closed) {
        return same(vec![]);
    }
    if let Event::Selected { provider, from_picker, accounts } = &event {
        if d.provider().is_some_and(|p| p.id == *provider) {
            return same(vec![]);
        }
        let session = d.session + 1;
        let (start, effects) = conn::start();
        let leaving = d.provider().map(|p| leave(d.session, p)).unwrap_or_default();
        let step = entry(provider, *from_picker, accounts, start);
        let p = Provider { id: provider.clone(), accounts: accounts.clone(), step, closed: false };
        let group = if d.is_picker() { d.group.clone() } else { None };
        return (Dialog { session, group, mode: Mode::Provider(Box::new(p)), ..d.clone() }, [leaving, wrap(session, provider, effects)].concat());
    }
    match &d.mode {
        Mode::Picker => match event {
            Event::CustomOpened => (Dialog { session: d.session + 1, group: None, mode: Mode::Custom { step: CustomStep::Endpoint, submit: CustomSubmit::default() }, ..d.clone() }, vec![]),
            Event::GroupSelected(group) => (Dialog { group: Some(group), ..d.clone() }, vec![]),
            // The header's root leads from a group back to every provider.
            Event::Navigate(BackTarget::Picker) => (Dialog { group: None, ..d.clone() }, vec![]),
            _ => same(vec![]),
        },
        Mode::Custom { step, submit } => custom_transition(d, *step, submit, event),
        Mode::Provider(p) => provider_transition(d, p, event),
    }
}

fn custom_transition(d: &Dialog, step: CustomStep, submit: &CustomSubmit, event: Event) -> Transition {
    let custom_event = match event {
        Event::Navigate(BackTarget::Picker) if !d.standalone => {
            return (Dialog { session: d.session + 1, group: None, mode: Mode::Picker, ..d.clone() }, vec![]);
        }
        Event::Navigate(BackTarget::CustomEndpoint) if step == CustomStep::Models && !submit.busy() => {
            return (Dialog { mode: Mode::Custom { step: CustomStep::Endpoint, submit: submit.clone() }, ..d.clone() }, vec![]);
        }
        Event::CustomStep(next_step) if !submit.busy() && next_step != step => {
            return (Dialog { mode: Mode::Custom { step: next_step, submit: submit.clone() }, ..d.clone() }, vec![]);
        }
        Event::CustomSubmitted(input) => CustomEvent::Submitted(input),
        Event::CustomSaveResult { session, attempt, result } if session == d.session => match result {
            Ok(()) => CustomEvent::SaveSucceeded { attempt },
            Err(error) => CustomEvent::SaveFailed { attempt, error: error.into_boxed_str() },
        },
        Event::CustomModelsLoaded { session, attempt } if session == d.session => CustomEvent::ModelsLoaded { attempt },
        Event::CustomTimedOut { session, attempt } if session == d.session => CustomEvent::TimedOut { attempt },
        _ => return (d.clone(), vec![]),
    };
    let (next_submit, raw_effects) = custom::transition(submit, custom_event);
    let mut created = None;
    let mut effects = Vec::new();
    for eff in raw_effects {
        match eff {
            CustomEffect::Save { attempt, input } => effects.push(Effect::CustomSave { session: d.session, attempt, input }),
            CustomEffect::StartTimer { attempt } => effects.push(Effect::CustomTimer { session: d.session, attempt }),
            CustomEffect::Sync => effects.push(Effect::Sync),
            CustomEffect::Created { provider_id, has_models } => created = Some((provider_id, has_models)),
        }
    }
    if let Some((provider_id, has_models)) = created {
        let p = Provider { id: provider_id.clone(), accounts: Accounts::default(), step: Step::Models, closed: false };
        let next = Dialog { session: d.session + 1, group: None, mode: Mode::Provider(Box::new(p.clone())), ..d.clone() };
        let (done, finish_effects) = finish(&next, &p, has_models, None, ReturnTo::Picker);
        effects.extend([Effect::Sync, Effect::Connected(provider_id.clone()), Effect::Reveal(provider_id)]);
        effects.extend(finish_effects);
        return (done, effects);
    }
    (Dialog { mode: Mode::Custom { step, submit: next_submit }, ..d.clone() }, effects)
}

fn provider_transition(d: &Dialog, p: &Provider, event: Event) -> Transition {
    let same = |effects| (d.clone(), effects);
    match event {
        // A breadcrumb targets a specific step. The root may skip the intermediate methods or
        // accounts step; a stale provider crumb must not choose a different destination.
        Event::Navigate(BackTarget::Picker) => to_picker(d, p, None),
        Event::Navigate(BackTarget::Group) => to_picker(d, p, d.group.clone()),
        Event::Navigate(target) if Some(target) == back_target(d) => back(d, p),
        Event::Navigate(_) => same(vec![]),
        Event::AccountsSynced(accounts) => synced(d, p, accounts),
        Event::Input(e) => match p.step.connect() {
            Some(c) => connect_transition(d, p, &p.step, conn::transition(c, e), None),
            None => same(vec![]),
        },
        Event::Result { event, catalog, .. } => {
            let Some(c) = p.step.connect() else {
                let (_, effects) = conn::transition(&Conn::Disposed, event);
                return same(wrap(d.session, &p.id, effects));
            };
            // The accounts list and Claude Agent's setup wait for the user, even with one method.
            let event = match event {
                ConnEvent::Loaded { attempt, catalog, .. } => {
                    ConnEvent::Loaded { attempt, catalog, manual: matches!(p.step, Step::Accounts { .. } | Step::Claude { .. }) }
                }
                e => e,
            };
            connect_transition(d, p, &p.step, conn::transition(c, event), catalog)
        }
        e => match &p.step {
            Step::Accounts { action, connect } => account(d, p, action, connect, e),
            Step::Claude { back, phase, connect } => claude(d, p, *back, phase, connect, e),
            Step::Models => models(d, p, e),
            Step::Connect { back, connect, .. } => match e {
                Event::LinkCopied { session, attempt_id, copied }
                    if session == d.session && conn::authorization(connect).is_some_and(|a| a.attempt == attempt_id) =>
                {
                    let step = Step::Connect { back: *back, copied: Some((attempt_id, copied)), connect: connect.clone() };
                    (with_step(d, p, step), vec![])
                }
                _ => same(vec![]),
            },
            Step::NoModels { .. } => same(vec![]),
        },
    }
}

fn with_step(d: &Dialog, p: &Provider, step: Step) -> Dialog {
    Dialog { mode: Mode::Provider(Box::new(Provider { step, ..p.clone() })), ..d.clone() }
}

fn current(d: &Dialog, session: u32) -> bool {
    d.provider().is_some_and(|p| !p.closed) && d.session == session
}

/// The first step: a healthy connected provider picked from the list shows its accounts.
fn entry(provider: &str, from_picker: bool, accounts: &Accounts, connect: Conn) -> Step {
    let claude = provider == CLAUDE;
    if from_picker && accounts.count > 0 && !(claude && accounts.problem) {
        return Step::Accounts { action: AccountAction::Idle, connect };
    }
    fresh(provider, ReturnTo::Picker, connect)
}

fn fresh(provider: &str, back: ReturnTo, connect: Conn) -> Step {
    if provider == CLAUDE {
        return Step::Claude { back, phase: ClaudePhase::Idle, connect };
    }
    Step::Connect { back, copied: None, connect }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BackTarget {
    Accounts,
    Methods,
    CustomEndpoint,
    Group,
    Picker,
}

/// Where Back goes from the step; none when there's nowhere to go.
pub fn back_target(d: &Dialog) -> Option<BackTarget> {
    if let Mode::Custom { step, submit } = &d.mode {
        return match step {
            CustomStep::Endpoint => (!d.standalone).then_some(BackTarget::Picker),
            CustomStep::Models => (!submit.busy()).then_some(BackTarget::CustomEndpoint),
        };
    }
    let p = d.provider()?;
    let picker = (!d.standalone).then_some(if d.group.is_some() { BackTarget::Group } else { BackTarget::Picker });
    match &p.step {
        Step::Models => None,
        Step::Accounts { .. } => picker,
        Step::NoModels { .. } => Some(BackTarget::Methods),
        Step::Claude { back, .. } => {
            if *back == ReturnTo::Accounts && p.accounts.count > 0 {
                Some(BackTarget::Accounts)
            } else {
                picker
            }
        }
        Step::Connect { back, connect, .. } => {
            let methods = conn::catalog(connect).map_or(0, |c| c.methods.len());
            if *back == ReturnTo::Accounts && p.accounts.count > 0 && (methods == 1 || matches!(connect, Conn::Choosing { .. })) {
                return Some(BackTarget::Accounts);
            }
            if (p.id == CONSOLE || methods > 1) && conn::sel(connect).is_some() {
                return Some(BackTarget::Methods);
            }
            picker
        }
    }
}

fn back(d: &Dialog, p: &Provider) -> Transition {
    let Some(target) = back_target(d) else { return (d.clone(), vec![]) };
    let Some(c) = p.step.connect() else { return (d.clone(), vec![]) };
    if target == BackTarget::Picker {
        return to_picker(d, p, None);
    }
    let (next, effects) = conn::transition(c, ConnEvent::Back);
    let effects = wrap(d.session, &p.id, effects);
    let step = match target {
        BackTarget::Accounts => Step::Accounts { action: AccountAction::Idle, connect: next },
        _ => Step::Connect {
            back: if matches!(p.step, Step::Accounts { .. }) { ReturnTo::Picker } else { p.step.back() },
            copied: None,
            connect: next,
        },
    };
    (with_step(d, p, step), effects)
}

fn to_picker(d: &Dialog, p: &Provider, group: Option<String>) -> Transition {
    if d.standalone {
        return (d.clone(), vec![]);
    }
    (Dialog { session: d.session + 1, group, mode: Mode::Picker, ..d.clone() }, leave(d.session, p))
}

/// Stops the sign-in the provider's step left running. Claude's check timer lands stale.
fn leave(session: u32, p: &Provider) -> Vec<Effect> {
    let Some(c) = p.step.connect() else { return vec![] };
    let (_, effects) = conn::transition(c, ConnEvent::Disposed);
    wrap(session, &p.id, effects)
}

fn synced(d: &Dialog, p: &Provider, accounts: Accounts) -> Transition {
    if p.accounts == accounts {
        return (d.clone(), vec![]);
    }
    let next = Provider { accounts, ..p.clone() };
    let step = match &p.step {
        Step::Accounts { action: AccountAction::Activating { .. } | AccountAction::Removing { .. }, .. } => p.step.clone(),
        Step::Accounts { action, connect } => after_accounts(&next, action.clone(), connect.clone()),
        s => s.clone(),
    };
    (Dialog { mode: Mode::Provider(Box::new(Provider { step, ..next })), ..d.clone() }, vec![])
}

/// Accounts that ran out, or a Claude Agent login that broke, leave the list for the setup.
fn after_accounts(p: &Provider, action: AccountAction, connect: Conn) -> Step {
    if p.accounts.count == 0 || (p.id == CLAUDE && p.accounts.problem) {
        return fresh(&p.id, ReturnTo::Picker, connect);
    }
    Step::Accounts { action, connect }
}
