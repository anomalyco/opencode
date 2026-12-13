//! Pure state machine for the OpenCode Go onboarding dialog
//! (`packages/app/src/onboarding/go-machine.ts`, `packages/app/src/providers/console-url.ts`,
//! `packages/util/src/go-models.ts`, `anomalyco/opencode#70437`, `#70448`, `#70524`).

use opencode_kit::model::Model;
use opencode_ui::go_meter::GoUsage;

/// OpenCode Console's public origin; core overrides it per credential when one names another.
pub const CONSOLE_URL: &str = "https://opencode.ai/console";
pub const GO_PROVIDER: &str = "opencode-go";

/// Go models Console serves only to workspaces whose privacy settings allow Global regions
/// ("Allow models hosted in China"), which a new workspace has off: inference refuses one with
/// `Account.RegionUnavailable`. Onboarding skips them because the client is told neither a
/// workspace's regions nor a model's. Mirrors `GLOBAL_REGION_MODELS` in
/// `packages/util/src/go-models.ts` (`anomalyco/opencode#70524`), so keep it in sync when a Go
/// model starts or stops needing Global regions.
const GLOBAL_REGION_MODELS: &[&str] = &["deepseek-v4-pro", "deepseek-v4-flash", "deepseek-flash"];

/// The provider controller's device-sign-in poll interval.
pub const SIGN_IN_POLL_MS: u64 = 500;
/// A device code that never reports its expiry fails after ten minutes.
pub const SIGN_IN_TIMEOUT_MS: i64 = 10 * 60_000;
/// One usage read after sign-in may take this long before the dialog offers Try again.
pub const CHECK_TIMEOUT_MS: i64 = 15_000;
/// Checkout checks usage this often while the window is focused, and more slowly while blurred.
pub const CHECKOUT_POLL_FOCUSED_MS: u64 = 3_000;
pub const CHECKOUT_POLL_BLURRED_MS: u64 = 15_000;
/// Checkout shows the slow copy after this long, and stops polling for Check again after the stall.
pub const CHECKOUT_SLOW_AFTER_MS: i64 = 3 * 60_000;
pub const CHECKOUT_STALLED_AFTER_MS: i64 = 30 * 60_000;
/// Activation waits this long for the synced catalog before it offers the model picker.
pub const MODEL_SYNC_TIMEOUT_MS: i64 = 8_000;
/// Consecutive usage failures that end the wait.
pub const USAGE_ERROR_LIMIT: u32 = 3;
/// A signed-out usage answer re-enters signing-in once; a second one ends the attempt instead of looping.
pub const SIGN_IN_NULL_RETRIES: u32 = 1;

pub use super::arm::GoArm;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoWorkspace {
    pub id: String,
    pub name: Option<String>,
}

/// Subset of `GET /api/experimental/usage/limits` needed by Go onboarding.
#[derive(Clone, Debug, PartialEq)]
pub struct GoUsageInfo {
    pub workspace: GoWorkspace,
    pub go: Option<GoUsage>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GoModelSelection {
    pub provider_id: String,
    pub model_id: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct GoContext {
    /// The window checkout returns to, sent as `window=`.
    pub window_id: String,
    /// Which rollout arm opened checkout, sent as `arm=` only when the app assigned one.
    pub arm: Option<GoArm>,
    /// Core's Console origin for the signed-in credential; the public Console when omitted.
    pub console_url: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CheckoutState {
    pub workspace: GoWorkspace,
    pub started_at: i64,
    pub focused: bool,
    pub errors: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoRetryFrom {
    SignIn,
    Check,
}

#[derive(Clone, Debug, PartialEq)]
pub enum GoState {
    Intro,
    SigningIn {
        started_at: i64,
        null_retries: u32,
    },
    Checking {
        /// When this usage read began, for the check timeout.
        checked_at: i64,
        /// The sign-in attempt this check followed, so a signed-out retry keeps its ten-minute deadline.
        sign_in_started_at: i64,
        null_retries: u32,
    },
    Checkout(CheckoutState),
    Slow(CheckoutState),
    Stalled(CheckoutState),
    Activating {
        workspace: GoWorkspace,
        usage: GoUsageInfo,
        started_at: i64,
    },
    Active {
        workspace: GoWorkspace,
        usage: GoUsageInfo,
        /// The Go model new sessions use, when one is selected or already chosen.
        model: Option<GoModelSelection>,
        /// True when the catalog has no Go model activation can select on its own, so the dialog
        /// offers its picker.
        needs_model_choice: bool,
    },
    /// Reserved for a workspace member who cannot subscribe the workspace.
    NotAdmin {
        workspace: GoWorkspace,
    },
    Failed {
        workspace: Option<GoWorkspace>,
        retry_from: GoRetryFrom,
    },
    Cancelled {
        workspace: Option<GoWorkspace>,
        /// The next app focus checks once more; later ones stay silent.
        checked: bool,
    },
}

impl GoState {
    /// Whether this state is waiting on an external action and blocks backdrop dismissal.
    pub fn is_waiting(&self) -> bool {
        !matches!(
            self,
            Self::Intro
                | Self::Failed { .. }
                | Self::NotAdmin { .. }
                | Self::Active { .. }
                | Self::Cancelled { .. }
        )
    }

    /// Next wall-clock deadline (`now_ms`) at which `GoEvent::Tick` would change state.
    pub fn next_deadline_ms(&self) -> Option<i64> {
        match self {
            Self::SigningIn { started_at, .. } => Some(started_at.saturating_add(SIGN_IN_TIMEOUT_MS)),
            Self::Checking { checked_at, .. } => Some(checked_at.saturating_add(CHECK_TIMEOUT_MS)),
            Self::Checkout(c) => Some(c.started_at.saturating_add(CHECKOUT_SLOW_AFTER_MS)),
            Self::Slow(c) => Some(c.started_at.saturating_add(CHECKOUT_STALLED_AFTER_MS)),
            Self::Activating { started_at, .. } => Some(started_at.saturating_add(MODEL_SYNC_TIMEOUT_MS)),
            Self::Intro
            | Self::Stalled(_)
            | Self::Active { .. }
            | Self::NotAdmin { .. }
            | Self::Failed { .. }
            | Self::Cancelled { .. } => None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoDeepLink {
    ConsoleAuthorized { window_id: String },
    GoActivated,
}

#[derive(Clone, Debug)]
pub enum GoEvent {
    Start { at: i64 },
    SignInComplete { at: i64 },
    SignInExpired,
    SignInError,
    Usage { at: i64, info: Option<GoUsageInfo> },
    UsageError { at: i64 },
    Tick { now: i64 },
    Focus { focused: bool, at: i64 },
    DeepLink { link: GoDeepLink, at: i64 },
    Cancel,
    ReopenCheckout,
    CheckAgain { at: i64 },
    ModelsSynced {
        models: Vec<Model>,
        selection: Option<GoModelSelection>,
    },
    Retry { at: i64 },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GoEffect {
    StartSignIn,
    PollStatus { delay_ms: u64 },
    OpenCheckout { url: String },
    ReadUsage,
    Refresh,
    SelectModel { model: GoModelSelection },
    StopPolling,
}

/// A workspace's Go page in Console (`goURL`, `packages/app/src/providers/console-url.ts`).
pub fn go_url(workspace_id: &str, ctx: &GoContext) -> String {
    let base = ctx.console_url.as_deref().unwrap_or(CONSOLE_URL).trim_end_matches('/');
    let mut url = format!("{base}/{}/go", encode_uri_component(workspace_id));
    if ctx.window_id.is_empty() {
        return url;
    }
    url.push_str("?from=desktop&window=");
    url.push_str(&encode_uri_component(&ctx.window_id));
    if let Some(arm) = ctx.arm {
        url.push_str("&arm=");
        url.push_str(arm.as_str());
    }
    url
}

fn encode_uri_component(s: &str) -> String {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => {
                out.push('%');
                out.push(HEX[(b >> 4) as usize] as char);
                out.push(HEX[(b & 0x0f) as usize] as char);
            }
        }
    }
    out
}

/// The delay before the next checkout check, or `None` when this state does not poll.
pub fn go_poll_delay(state: &GoState) -> Option<u64> {
    match state {
        GoState::Checkout(c) | GoState::Slow(c) => {
            Some(if c.focused { CHECKOUT_POLL_FOCUSED_MS } else { CHECKOUT_POLL_BLURRED_MS })
        }
        _ => None,
    }
}

/// Whether the catalog lists any non-speed OpenCode Go model (including ones that need Global
/// regions), so activation finishes once Go models arrive instead of waiting out the sync timeout.
pub fn has_go_model(models: &[Model]) -> bool {
    models.iter().any(|m| m.provider() == GO_PROVIDER && !m.is_speed())
}

/// The first Go model a workspace with the default privacy regions can use, in catalog order:
/// not a speed variant, and not one Console serves only where Global regions are allowed
/// (`firstAllowedGoModel`, `packages/util/src/go-models.ts`). Deprecated entries are already
/// filtered out when the catalog list is parsed.
pub fn first_go_model(models: &[Model]) -> Option<&Model> {
    models
        .iter()
        .find(|m| m.provider() == GO_PROVIDER && !m.is_speed() && !GLOBAL_REGION_MODELS.contains(&m.id()))
}

/// The model activation selects itself: the first non-deprecated Go model in catalog order that a
/// workspace with the default privacy regions can use, but only when the current selection is
/// unset or a free model. A BYOK or configured model is never replaced, and neither is a Go model
/// the workspace already uses.
pub fn select_go_model(models: &[Model], current: Option<&GoModelSelection>) -> Option<GoModelSelection> {
    if let Some(cur) = current {
        let selected = models
            .iter()
            .find(|m| m.provider() == cur.provider_id && m.id() == cur.model_id);
        if !selected.is_some_and(Model::free) {
            return None;
        }
    }
    let go = first_go_model(models)?;
    Some(GoModelSelection {
        provider_id: go.provider().to_owned(),
        model_id: go.id().to_owned(),
    })
}

pub fn transition(state: GoState, ctx: &GoContext, event: GoEvent) -> (GoState, Vec<GoEffect>) {
    match event {
        GoEvent::Start { at } => match state {
            GoState::Intro => (
                GoState::SigningIn { started_at: at, null_retries: 0 },
                vec![GoEffect::StartSignIn, GoEffect::PollStatus { delay_ms: SIGN_IN_POLL_MS }],
            ),
            other => (other, Vec::new()),
        },
        GoEvent::SignInComplete { at } => match state {
            GoState::SigningIn { started_at, null_retries } => (
                GoState::Checking { checked_at: at, sign_in_started_at: started_at, null_retries },
                vec![GoEffect::StopPolling, GoEffect::ReadUsage],
            ),
            other => (other, Vec::new()),
        },
        GoEvent::SignInExpired | GoEvent::SignInError => match state {
            GoState::SigningIn { .. } => failed(None, GoRetryFrom::SignIn),
            other => (other, Vec::new()),
        },
        GoEvent::Usage { at, info } => on_usage(state, ctx, at, info),
        GoEvent::UsageError { at } => on_usage_error(state, at),
        GoEvent::Tick { now } => on_tick(state, now),
        GoEvent::Focus { focused, at } => on_focus(state, focused, at),
        GoEvent::DeepLink { link, at } => on_deep_link(state, ctx, link, at),
        GoEvent::Cancel => on_cancel(state),
        GoEvent::ReopenCheckout => match &state {
            GoState::Checkout(c) | GoState::Slow(c) | GoState::Stalled(c) => {
                let url = go_url(&c.workspace.id, ctx);
                (state, vec![GoEffect::OpenCheckout { url }])
            }
            _ => (state, Vec::new()),
        },
        GoEvent::CheckAgain { at } => match state {
            GoState::Stalled(c) => (
                GoState::Checkout(CheckoutState {
                    workspace: c.workspace,
                    started_at: at,
                    focused: c.focused,
                    errors: 0,
                }),
                vec![GoEffect::ReadUsage],
            ),
            other => (other, Vec::new()),
        },
        GoEvent::ModelsSynced { models, selection } => match state {
            GoState::Activating { workspace, usage, .. } => {
                let go = first_go_model(&models);
                let selected = select_go_model(&models, selection.as_ref());
                let model = selected
                    .clone()
                    .or_else(|| selection.filter(|s| s.provider_id == GO_PROVIDER));
                let effects = selected
                    .map(|m| vec![GoEffect::SelectModel { model: m }])
                    .unwrap_or_default();
                (
                    GoState::Active { workspace, usage, model, needs_model_choice: go.is_none() },
                    effects,
                )
            }
            other => (other, Vec::new()),
        },
        GoEvent::Retry { at } => match state {
            GoState::Failed { retry_from: GoRetryFrom::SignIn, .. } => (
                GoState::SigningIn { started_at: at, null_retries: 0 },
                vec![GoEffect::StartSignIn, GoEffect::PollStatus { delay_ms: SIGN_IN_POLL_MS }],
            ),
            GoState::Failed { retry_from: GoRetryFrom::Check, .. } => (
                GoState::Checking { checked_at: at, sign_in_started_at: at, null_retries: 0 },
                vec![GoEffect::ReadUsage],
            ),
            other => (other, Vec::new()),
        },
    }
}

fn on_usage(state: GoState, ctx: &GoContext, at: i64, info: Option<GoUsageInfo>) -> (GoState, Vec<GoEffect>) {
    match state {
        GoState::Checking { sign_in_started_at, null_retries, .. } => match info {
            None => {
                if null_retries >= SIGN_IN_NULL_RETRIES {
                    return failed(None, GoRetryFrom::SignIn);
                }
                (
                    GoState::SigningIn {
                        started_at: sign_in_started_at,
                        null_retries: null_retries + 1,
                    },
                    vec![GoEffect::PollStatus { delay_ms: SIGN_IN_POLL_MS }],
                )
            }
            Some(info) if info.go.is_some() => activating(info, at),
            Some(info) => checkout(ctx, info, at),
        },
        GoState::Checkout(c) => match info {
            None => failed(Some(c.workspace), GoRetryFrom::Check),
            Some(info) if info.go.is_some() => activating(info, at),
            Some(info) => checkout_at(false, CheckoutState { workspace: info.workspace, errors: 0, ..c }, at),
        },
        GoState::Slow(c) => match info {
            None => failed(Some(c.workspace), GoRetryFrom::Check),
            Some(info) if info.go.is_some() => activating(info, at),
            Some(info) => checkout_at(true, CheckoutState { workspace: info.workspace, errors: 0, ..c }, at),
        },
        GoState::Stalled(_) | GoState::Cancelled { .. } => match info {
            Some(info) if info.go.is_some() => activating(info, at),
            _ => (state, Vec::new()),
        },
        other => (other, Vec::new()),
    }
}

fn on_usage_error(state: GoState, at: i64) -> (GoState, Vec<GoEffect>) {
    match state {
        GoState::Checking { .. } => failed(None, GoRetryFrom::Check),
        GoState::Checkout(mut c) => {
            c.errors = c.errors.saturating_add(1);
            if c.errors >= USAGE_ERROR_LIMIT {
                return failed(Some(c.workspace), GoRetryFrom::Check);
            }
            checkout_at(false, c, at)
        }
        GoState::Slow(mut c) => {
            c.errors = c.errors.saturating_add(1);
            if c.errors >= USAGE_ERROR_LIMIT {
                return failed(Some(c.workspace), GoRetryFrom::Check);
            }
            checkout_at(true, c, at)
        }
        other => (other, Vec::new()),
    }
}

fn on_tick(state: GoState, now: i64) -> (GoState, Vec<GoEffect>) {
    match state {
        GoState::SigningIn { started_at, .. } if now.saturating_sub(started_at) >= SIGN_IN_TIMEOUT_MS => {
            failed(None, GoRetryFrom::SignIn)
        }
        GoState::Checking { checked_at, .. } if now.saturating_sub(checked_at) >= CHECK_TIMEOUT_MS => {
            failed(None, GoRetryFrom::Check)
        }
        GoState::Checkout(c) => checkout_at(false, c, now),
        GoState::Slow(c) => checkout_at(true, c, now),
        GoState::Activating { workspace, usage, started_at }
            if now.saturating_sub(started_at) >= MODEL_SYNC_TIMEOUT_MS =>
        {
            (GoState::Active { workspace, usage, model: None, needs_model_choice: true }, Vec::new())
        }
        other => (other, Vec::new()),
    }
}

fn on_focus(state: GoState, focused: bool, at: i64) -> (GoState, Vec<GoEffect>) {
    match state {
        GoState::Checkout(mut c) => {
            if c.focused == focused {
                return (GoState::Checkout(c), Vec::new());
            }
            c.focused = focused;
            if !focused {
                return (GoState::Checkout(c), Vec::new());
            }
            let (next, mut effects) = checkout_at(false, c, at);
            effects.insert(0, GoEffect::ReadUsage);
            (next, effects)
        }
        GoState::Slow(mut c) => {
            if c.focused == focused {
                return (GoState::Slow(c), Vec::new());
            }
            c.focused = focused;
            if !focused {
                return (GoState::Slow(c), Vec::new());
            }
            let (next, mut effects) = checkout_at(true, c, at);
            effects.insert(0, GoEffect::ReadUsage);
            (next, effects)
        }
        GoState::Stalled(mut c) => {
            c.focused = focused;
            (GoState::Stalled(c), Vec::new())
        }
        GoState::Cancelled { workspace, checked } => {
            if !focused || checked {
                return (GoState::Cancelled { workspace, checked }, Vec::new());
            }
            (GoState::Cancelled { workspace, checked: true }, vec![GoEffect::ReadUsage])
        }
        other => (other, Vec::new()),
    }
}

fn on_deep_link(state: GoState, ctx: &GoContext, link: GoDeepLink, at: i64) -> (GoState, Vec<GoEffect>) {
    let for_this_window = match &link {
        GoDeepLink::GoActivated => true,
        GoDeepLink::ConsoleAuthorized { window_id } => *window_id == ctx.window_id,
    };
    if !for_this_window {
        return (state, Vec::new());
    }
    match state {
        GoState::Checkout(_) | GoState::Slow(_) => (state, vec![GoEffect::ReadUsage]),
        GoState::Stalled(c) => (
            GoState::Checkout(CheckoutState {
                workspace: c.workspace,
                started_at: at,
                focused: c.focused,
                errors: 0,
            }),
            vec![GoEffect::ReadUsage],
        ),
        GoState::Cancelled { workspace, .. } => {
            (GoState::Cancelled { workspace, checked: true }, vec![GoEffect::ReadUsage])
        }
        other => (other, Vec::new()),
    }
}

fn on_cancel(state: GoState) -> (GoState, Vec<GoEffect>) {
    match state {
        GoState::SigningIn { .. } => (GoState::Intro, vec![GoEffect::StopPolling]),
        GoState::Checking { .. } => {
            (GoState::Cancelled { workspace: None, checked: false }, vec![GoEffect::StopPolling])
        }
        GoState::Checkout(c) | GoState::Slow(c) | GoState::Stalled(c) => (
            GoState::Cancelled { workspace: Some(c.workspace), checked: false },
            vec![GoEffect::StopPolling],
        ),
        GoState::Activating { workspace, .. } => (
            GoState::Cancelled { workspace: Some(workspace), checked: false },
            vec![GoEffect::StopPolling],
        ),
        other => (other, Vec::new()),
    }
}

fn activating(info: GoUsageInfo, at: i64) -> (GoState, Vec<GoEffect>) {
    (
        GoState::Activating { workspace: info.workspace.clone(), usage: info, started_at: at },
        vec![GoEffect::StopPolling, GoEffect::Refresh],
    )
}

fn checkout(ctx: &GoContext, info: GoUsageInfo, at: i64) -> (GoState, Vec<GoEffect>) {
    let url = go_url(&info.workspace.id, ctx);
    (
        GoState::Checkout(CheckoutState {
            workspace: info.workspace,
            started_at: at,
            focused: true,
            errors: 0,
        }),
        vec![GoEffect::OpenCheckout { url }],
    )
}

fn checkout_at(is_slow: bool, c: CheckoutState, at: i64) -> (GoState, Vec<GoEffect>) {
    let elapsed = at.saturating_sub(c.started_at);
    if elapsed >= CHECKOUT_STALLED_AFTER_MS {
        return (GoState::Stalled(c), vec![GoEffect::StopPolling]);
    }
    if !is_slow && elapsed >= CHECKOUT_SLOW_AFTER_MS {
        return (GoState::Slow(c), Vec::new());
    }
    let next = if is_slow { GoState::Slow(c) } else { GoState::Checkout(c) };
    (next, Vec::new())
}

fn failed(workspace: Option<GoWorkspace>, retry_from: GoRetryFrom) -> (GoState, Vec<GoEffect>) {
    (GoState::Failed { workspace, retry_from }, vec![GoEffect::StopPolling])
}

