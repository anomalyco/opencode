//! Go onboarding dialog (`packages/app/src/onboarding/go-driver.tsx`, `go-dialog.tsx`,
//! `go-machine.ts`, `anomalyco/opencode#70437`, `#70447`, `#70448`): headless OpenCode Console
//! device sign-in, browser checkout, focus/deep-link usage polling, catalog refresh, automatic Go
//! model selection, and one-shot late activation on app focus after a cancelled checkout.

pub mod arm;
mod driver;
mod hero;
pub mod machine;
mod view;
mod wire;

use std::time::Duration;

use opencode_kit::integration::Authorization;
use opencode_kit::servers::ServerKey;
use rune::{Key, KeyEvent, Tx};

use crate::dialog::CONSOLE;
use crate::{ConnectHost, ConnectJob, ConnectReply, ConnectRequest, Modal, ModalEvent};

pub use arm::{
    GO_INSTALL_ID_KEY, GO_ONBOARDING_EXPERIMENT, GoArm, fixture_install_id, go_arm_answer,
    go_onboarding_arm, go_onboarding_arm_for, go_onboarding_enabled, has_arm_field,
};
pub(crate) use driver::{apply_reply, on_late_refresh_complete, on_refresh_complete};
pub use machine::{
    CheckoutState, GoContext, GoDeepLink, GoEffect, GoEvent, GoModelSelection, GoRetryFrom,
    GoState, GoUsageInfo, GoWorkspace,
};
pub use view::{dialog, layer};
pub(crate) use wire::execute_request;
pub use wire::{ConsolePollStatus, GoReply, GoRequest, GoUsageOutcome};

/// User action dispatched from the Go onboarding dialog view.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GoAction {
    Start,
    Close,
    Cancel,
    Reopen,
    CheckAgain,
    Retry,
    SwitchWorkspace,
    ViewUsage,
    ChooseModel,
    OpenSignIn,
    CopySignIn,
}

impl GoAction {
    pub(super) fn key(self) -> &'static str {
        match self {
            Self::Start => "start",
            Self::Close => "close",
            Self::Cancel => "cancel",
            Self::Reopen => "reopen",
            Self::CheckAgain => "checkAgain",
            Self::Retry => "retry",
            Self::SwitchWorkspace => "switchWorkspace",
            Self::ViewUsage => "viewUsage",
            Self::ChooseModel => "chooseModel",
            Self::OpenSignIn => "openSignIn",
            Self::CopySignIn => "copySignIn",
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum SignInPhase {
    Loading,
    Starting,
    Waiting { auth: Authorization, browser_failed: bool, copied: bool },
    Complete,
    Failed,
}

#[derive(Clone, Debug)]
pub(super) struct GoSignIn {
    pub(super) id: u64,
    pub(super) phase: SignInPhase,
}

/// One-shot focus recheck left behind when a checkout is cancelled before payment lands
/// (`recheck` in `packages/app/src/onboarding/go-driver.tsx:39,259-285`).
#[derive(Clone, Debug)]
pub struct LateRecheck {
    pub generation: u64,
    pub server: ServerKey,
    pub dir: Option<String>,
    pub scope: Option<String>,
}

/// Live state for one open Go onboarding dialog.
pub struct GoOnboarding {
    pub session: u64,
    pub server: ServerKey,
    pub dir: Option<String>,
    pub scope: Option<String>,
    pub ctx: GoContext,
    pub state: GoState,
    pub signed_in_info: Option<GoUsageInfo>,
    pub synced: bool,
    pub(super) poll_gen: u64,
    pub(super) deadline_gen: u64,
    pub(super) sign_in_seq: u64,
    pub(super) sign_in: Option<GoSignIn>,
}

impl GoOnboarding {
    pub(super) fn signed_in_name(&self) -> Option<String> {
        let info = self.signed_in_info.as_ref()?;
        Some(
            info.workspace
                .name
                .clone()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| opencode_i18n::t!("usage.workspace.fallback").to_owned()),
        )
    }

    pub(super) fn sign_in_help(&self) -> Option<bool> {
        let sign_in = self.sign_in.as_ref()?;
        match &sign_in.phase {
            SignInPhase::Waiting { browser_failed: true, copied, .. } => Some(*copied),
            _ => None,
        }
    }
}

/// Opens the Go onboarding dialog for the active composer's location.
pub fn open(host: &mut dyn ConnectHost, tx: &mut Tx) {
    let dir = host.agent_directory().filter(|d| !d.is_empty());
    open_at(host, dir, false, tx);
}

/// Opens the Go onboarding dialog for `dir` (`None` reads the server's default location).
/// When `from_settings` is true, no composer model selection is attached (`openGoOnboarding`,
/// `packages/app/src/onboarding/go-dialog.tsx`, `opencode#70458`).
pub fn open_at(host: &mut dyn ConnectHost, dir: Option<String>, from_settings: bool, tx: &mut Tx) {
    tx.instant();
    if host.connect().is_open() {
        crate::connect_event(host, crate::dialog::Event::Disposed, tx);
    }
    host.before_dialog_open();
    // Opening a fresh dialog drops any recheck left behind by an earlier cancelled checkout.
    host.connect_mut().late_recheck = None;
    let session = next_session(host);
    let server = host.server_key();
    let dir = dir.filter(|d| !d.is_empty());
    let scope = (!from_settings).then(|| host.picker_scope());
    let ctx = GoContext {
        window_id: host.window_id().to_owned(),
        arm: host.go_onboarding_arm(dir.as_deref()),
        console_url: None,
    };
    let modal = GoOnboarding {
        session,
        server,
        dir: dir.clone(),
        scope,
        ctx,
        state: GoState::Intro,
        signed_in_info: None,
        synced: false,
        poll_gen: 0,
        deadline_gen: 0,
        sign_in_seq: 0,
        sign_in: None,
    };
    crate::apply_modal(host, ModalEvent::OpenGoOnboarding(Box::new(modal)), tx);
    // Probe usage silently so the intro screen shows "Signed in to <workspace>" + "Continue to checkout"
    // when already signed in to OpenCode Console (`go-driver.tsx:249`).
    if host.is_live() {
        spawn_go(host, Duration::ZERO, GoRequest::ReadUsage { session, dir, silent_intro: true });
    }
}

/// Opens a synthetic Go onboarding dialog state directly for scene previews.
pub fn preview(
    host: &mut dyn ConnectHost,
    state: GoState,
    signed_in_info: Option<GoUsageInfo>,
    browser_failed: bool,
) {
    host.connect_mut().late_recheck = None;
    let session = next_session(host);
    let sign_in = browser_failed.then(|| GoSignIn {
        id: 1,
        phase: SignInPhase::Waiting {
            auth: Authorization {
                attempt: "con_preview".into(),
                url: "https://opencode.ai/console/device?user_code=ABCD-1234".into(),
                instructions: String::new(),
                code: false,
                paste: false,
                notice: None,
                created: 0,
                expires: 0,
            },
            browser_failed: true,
            copied: false,
        },
    });
    let modal = GoOnboarding {
        session,
        server: host.server_key(),
        dir: None,
        scope: None,
        ctx: GoContext { window_id: "preview".into(), arm: host.go_onboarding_arm(None), console_url: None },
        state,
        signed_in_info,
        synced: false,
        poll_gen: 0,
        deadline_gen: 0,
        sign_in_seq: u64::from(browser_failed),
        sign_in,
    };
    host.connect_mut().modal = Modal::GoOnboarding(Box::new(modal));
}

/// Closes the Go onboarding dialog, cancelling any active checkout (and arming the one-shot late
/// focus recheck when closing mid-checkout).
pub fn close(host: &mut dyn ConnectHost, tx: &mut Tx) {
    if !host.connect().is_go_onboarding_open() {
        return;
    }
    tx.instant();
    driver::dispatch(host, GoEvent::Cancel, tx);
    if host.connect().is_go_onboarding_open() {
        crate::apply_modal(host, ModalEvent::CloseGoOnboarding, tx);
    }
}

/// Keyboard handler while the Go onboarding dialog is open.
pub fn key(host: &mut dyn ConnectHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(go) = host.connect().go_onboarding() else {
        return false;
    };
    if ev.key == Key::Escape {
        if go.state.is_waiting() {
            act(host, GoAction::Cancel, tx);
        } else {
            close(host, tx);
        }
    }
    true
}

/// Window focus/blur hook: updates checkout polling pace when open, or triggers the one-shot late
/// activation recheck on focus after a cancelled checkout.
pub fn on_focus(host: &mut dyn ConnectHost, focused: bool, tx: &mut Tx) {
    if host.connect().is_go_onboarding_open() {
        let at = host.now_ms();
        driver::dispatch(host, GoEvent::Focus { focused, at }, tx);
        return;
    }
    if !focused || !host.is_live() {
        return;
    }
    let server = host.server_key();
    let matches_server = host
        .connect()
        .late_recheck
        .as_ref()
        .is_some_and(|r| r.server == server);
    if !matches_server {
        return;
    }
    let Some(recheck) = host.connect_mut().late_recheck.take() else {
        return;
    };
    spawn_go(
        host,
        Duration::ZERO,
        GoRequest::ReadUsageLate {
            generation: recheck.generation,
            dir: recheck.dir,
            scope: recheck.scope,
        },
    );
}

/// Deep-link hook for `console/authorized?window=<id>` and `go/activated`.
pub fn on_deep_link(host: &mut dyn ConnectHost, link: GoDeepLink, tx: &mut Tx) {
    if !host.connect().is_go_onboarding_open() {
        return;
    }
    let at = host.now_ms();
    driver::dispatch(host, GoEvent::DeepLink { link, at }, tx);
}

/// Catalog sync hook: advances `Activating` once a Go model arrives in the catalog.
pub fn on_catalogs_changed(host: &mut dyn ConnectHost, tx: &mut Tx) {
    driver::try_complete_activation(host, tx);
}

/// Executes a user action button from the Go onboarding dialog view.
pub(super) fn act(host: &mut dyn ConnectHost, action: GoAction, tx: &mut Tx) {
    let at = host.now_ms();
    match action {
        GoAction::Start => driver::dispatch(host, GoEvent::Start { at }, tx),
        GoAction::Cancel => driver::dispatch(host, GoEvent::Cancel, tx),
        GoAction::Reopen => driver::dispatch(host, GoEvent::ReopenCheckout, tx),
        GoAction::CheckAgain => driver::dispatch(host, GoEvent::CheckAgain { at }, tx),
        GoAction::Retry => driver::dispatch(host, GoEvent::Retry { at }, tx),
        GoAction::ViewUsage => {
            crate::apply_modal(host, ModalEvent::CloseGoOnboarding, tx);
            host.open_usage(tx);
        }
        GoAction::ChooseModel => {
            let has_scope = host.connect().go_onboarding().is_some_and(|go| go.scope.is_some());
            crate::apply_modal(host, ModalEvent::CloseGoOnboarding, tx);
            if has_scope {
                host.open_go_model_picker(tx);
            }
        }
        GoAction::SwitchWorkspace => {
            let from_settings = host.connect().go_onboarding().is_some_and(|go| go.scope.is_none());
            crate::open_accounts(host, CONSOLE, from_settings, tx);
        }
        GoAction::OpenSignIn => {
            let open_info = host.connect().go_onboarding().and_then(|go| {
                let sign_in = go.sign_in.as_ref()?;
                let SignInPhase::Waiting { auth, .. } = &sign_in.phase else { return None };
                Some((go.session, sign_in.id, auth.attempt.clone(), auth.url.clone()))
            });
            if let Some((session, sign_in_id, attempt_id, url)) = open_info {
                let opened = !host.is_headless() && host.open_external(&url, tx);
                host.spawn_job(ConnectJob::Defer {
                    reply: ConnectReply::GoOnboarding(Box::new(GoReply::BrowserOpened {
                        session,
                        sign_in_id,
                        attempt_id,
                        opened,
                    })),
                });
            }
        }
        GoAction::CopySignIn => {
            let url = host.connect_mut().go_onboarding_mut().and_then(|go| {
                let sign_in = go.sign_in.as_mut()?;
                let SignInPhase::Waiting { auth, copied, .. } = &mut sign_in.phase else { return None };
                *copied = true;
                Some(auth.url.clone())
            });
            if let Some(url) = url {
                tx.copy(url);
                tx.instant();
            }
        }
        GoAction::Close => close(host, tx),
    }
}

fn next_session(host: &mut dyn ConnectHost) -> u64 {
    let c = host.connect_mut();
    c.go_session_seq = c.go_session_seq.wrapping_add(1);
    c.go_session_seq
}

pub(super) fn spawn_go(host: &mut dyn ConnectHost, delay: Duration, request: GoRequest) {
    host.spawn_job(ConnectJob::Server {
        delay,
        request: ConnectRequest::GoOnboarding(Box::new(request)),
    });
}