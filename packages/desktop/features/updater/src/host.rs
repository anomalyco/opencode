//! Shared `UpdaterService` bridge, per-window handle, quit-consent hook, and poll loop.

use std::cell::{Cell, RefCell};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};

use rune::{Tx, Waker};
use rune_update::machine::View;
use rune_update::policy::{self, Decision, StartInputs};
use rune_update::service::{QuitDecision, QuitRequester, UpdaterService};

use crate::requests::answer_waiting;
use crate::state::{
    DiagnosticSnapshot, Lifecycle, LifecycleEffect, LifecycleEvent, StateView, step, view_state,
};
use crate::{
    AUTO_CHECK_PREF, INSTALL_ON_QUIT_PREF, ISOLATED, UpdaterHost, config, config_os, store,
};

#[derive(Default)]
pub struct Updater {
    pub version: String,
    pub channel: String,
    state: Lifecycle,
}

/// Tracks whether `AppHandle::request_quit_then(QuitReason::Update, ...)` approved a handoff
/// whose restart has not yet reached `tx.quit()`/`tx.relaunch()`, so a failed or superseded
/// restart calls `tx.cancel_quit()` instead of leaving stale `QuitReason::Update` armed.
#[repr(u8)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum HandoffConsent {
    #[default]
    Idle = 0,
    Approved = 1,
}

thread_local! {
    static SHARED: RefCell<Option<Rc<RefCell<UpdaterService>>>> = const { RefCell::new(None) };
    static WINDOWS: Cell<usize> = const { Cell::new(0) };
}

static INSTALL_ON_QUIT_ACTIVE: AtomicBool = AtomicBool::new(false);
static HANDOFF_QUIT: AtomicBool = AtomicBool::new(false);
static RELAUNCH_ON_QUIT: AtomicBool = AtomicBool::new(false);
static QUIT_INSTALL_HANDED_OFF: AtomicBool = AtomicBool::new(false);
static QUIT_INSTALL: Mutex<Option<std::thread::JoinHandle<()>>> = Mutex::new(None);
static HANDOFF_CONSENT: AtomicU8 = AtomicU8::new(HandoffConsent::Idle as u8);
static WAKE_SEQ: AtomicU64 = AtomicU64::new(0);
static POLLED_WAKE_SEQ: AtomicU64 = AtomicU64::new(0);

/// Records an incoming updater wake before notifying the host event loop.
#[inline]
pub fn note_wake() {
    WAKE_SEQ.fetch_add(1, Ordering::Release);
}

/// Monotonic wake counter folded into cadence certificates so pending updater wakes invalidate them.
#[inline]
pub fn wake_seq() -> u64 {
    WAKE_SEQ.load(Ordering::Acquire)
}

/// True when an updater wake arrived after the last `poll()` snapshot of `WAKE_SEQ`.
#[inline]
pub fn has_pending_wake() -> bool {
    WAKE_SEQ.load(Ordering::Acquire) != POLLED_WAKE_SEQ.load(Ordering::Acquire)
}

#[inline]
fn acknowledge_wake(seq: u64) {
    POLLED_WAKE_SEQ.store(seq, Ordering::Release);
}

fn wrap_wake(waker: Waker) -> Waker {
    Arc::new(move || {
        note_wake();
        waker();
    })
}

fn set_handoff_consent(next: HandoffConsent) {
    HANDOFF_CONSENT.store(next as u8, Ordering::Release);
}

fn take_stale_approved_consent(in_installing: bool) -> bool {
    !in_installing
        && HANDOFF_CONSENT
            .compare_exchange(
                HandoffConsent::Approved as u8,
                HandoffConsent::Idle as u8,
                Ordering::AcqRel,
                Ordering::Acquire,
            )
            .is_ok()
}

pub(crate) fn with_shared<R>(f: impl FnOnce(&Rc<RefCell<UpdaterService>>) -> R) -> Option<R> {
    SHARED.with(|shared| shared.borrow().as_ref().map(f))
}

impl Updater {
    pub(crate) fn service_ref(&self) -> Option<&Rc<RefCell<UpdaterService>>> {
        match &self.state {
            Lifecycle::Running { service, .. } => Some(service),
            Lifecycle::Idle | Lifecycle::WaitingProfile => None,
        }
    }

    pub fn service(&self) -> Option<Rc<RefCell<UpdaterService>>> {
        self.service_ref().cloned()
    }

    pub fn revision(&self) -> u64 {
        self.service_ref().map_or(0, |s| s.borrow().revision())
    }

    pub fn progress_revision(&self) -> u64 {
        self.service_ref()
            .map_or(0, |s| s.borrow().progress_revision())
    }

    pub fn manual_check_active(&self) -> bool {
        self.service_ref()
            .is_some_and(|s| s.borrow().is_manual_check_active())
    }

    pub fn closing(&mut self) {
        let LifecycleEffect::Detach(service) = step(&mut self.state, LifecycleEvent::Closing)
        else {
            return;
        };
        let left = WINDOWS.get().saturating_sub(1);
        WINDOWS.set(left);
        if left == 0 {
            set_handoff_consent(HandoffConsent::Idle);
            let started_ioq = service.borrow_mut().quitting();
            if started_ioq {
                INSTALL_ON_QUIT_ACTIVE.store(true, Ordering::Release);
                if let Some(handle) = service.borrow_mut().take_quit_handle() {
                    *QUIT_INSTALL.lock().unwrap_or_else(|e| e.into_inner()) = Some(handle);
                }
            }
            SHARED.with(|s| s.borrow_mut().take());
            acknowledge_wake(WAKE_SEQ.load(Ordering::Acquire));
        }
    }
}

pub fn set_auto_check(enabled: bool) {
    AUTO_CHECK_PREF.store(enabled, Ordering::Release);
    with_shared(|svc| svc.borrow_mut().set_auto_check_enabled(enabled));
}

pub fn set_install_on_quit(enabled: bool) {
    INSTALL_ON_QUIT_PREF.store(enabled, Ordering::Release);
    with_shared(|svc| svc.borrow_mut().set_install_on_quit(enabled));
}

/// True only once passive install-on-quit has latched during teardown (never during normal runtime).
pub fn installs_on_quit() -> bool {
    INSTALL_ON_QUIT_ACTIVE.load(Ordering::Acquire)
        || QUIT_INSTALL
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
}

pub fn supports_install_on_quit(s: &dyn UpdaterHost) -> bool {
    cfg!(any(target_os = "macos", windows))
        || s.updater()
            .service_ref()
            .is_some_and(|svc| svc.borrow().supports_install_on_quit())
}

pub fn handoff_quit() -> bool {
    HANDOFF_QUIT.load(Ordering::Acquire)
}

/// Arms passive install-on-quit relaunch coordination when a verified update is staged to apply
/// on exit, so `App/Restart` lets the updater install and relaunch instead of racing it.
pub fn arm_relaunch_on_quit() -> bool {
    if rune::session_ending() || opencode_storage::holds_profile() == Some(false) {
        RELAUNCH_ON_QUIT.store(false, Ordering::Release);
        return false;
    }
    let armed = with_shared(|svc| svc.borrow().installs_on_quit()).unwrap_or(false);
    if armed {
        QUIT_INSTALL_HANDED_OFF.store(false, Ordering::Release);
    }
    RELAUNCH_ON_QUIT.store(armed, Ordering::Release);
    armed
}

pub(crate) fn relaunch_on_quit() -> bool {
    RELAUNCH_ON_QUIT.load(Ordering::Acquire)
}

pub(crate) fn mark_quit_install_handed_off() {
    QUIT_INSTALL_HANDED_OFF.store(true, Ordering::Release);
}

pub fn finish_quit() {
    let handle = QUIT_INSTALL
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    if let Some(handle) = handle {
        handle.join().ok();
    }
    let want_relaunch = RELAUNCH_ON_QUIT.swap(false, Ordering::AcqRel);
    let handed_off = QUIT_INSTALL_HANDED_OFF.swap(false, Ordering::AcqRel);
    if want_relaunch && !handed_off && !handoff_quit() && !rune::session_ending() {
        rune::spawn_relaunch();
    }
}

pub fn shared_enabled() -> bool {
    with_shared(|svc| svc.borrow().snapshot().state != View::Disabled).unwrap_or(false)
}

pub fn start_decision() -> Decision {
    static DECISION: OnceLock<Decision> = OnceLock::new();
    let Some(cfg) = crate::registered_config() else {
        return decide_now(config::env("RUNE_DIRS_ROOT").is_some(), false);
    };
    *DECISION.get_or_init(|| decide_now((cfg.rooted)(), (cfg.harness_writes)()))
}

fn decide_now(rooted: bool, harness_writes: bool) -> Decision {
    policy::decide(StartInputs {
        headless: rune::is_headless(),
        rooted,
        harness_writes,
        opt_in: config::harness_opt_in(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HostGate {
    Policy(Decision),
    PackageManaged,
    EnvDisabled,
}

impl HostGate {
    fn allowed(self) -> bool {
        matches!(self, Self::Policy(d) if d.allowed())
    }

    const fn as_str(self) -> &'static str {
        match self {
            Self::Policy(decision) => decision_str(decision),
            Self::PackageManaged => "package_managed",
            Self::EnvDisabled => "env_disabled",
        }
    }
}

fn eval_host_gate(decision: Decision) -> HostGate {
    if !decision.allowed() || decision == Decision::OptedIn {
        return HostGate::Policy(decision);
    }
    if config::env_autoupdate_disabled() {
        return HostGate::EnvDisabled;
    }
    if config::is_nix_install() {
        return HostGate::PackageManaged;
    }
    HostGate::Policy(decision)
}

fn host_gate() -> HostGate {
    static GATE: OnceLock<HostGate> = OnceLock::new();
    if crate::registered_config().is_none() {
        return eval_host_gate(start_decision());
    }
    *GATE.get_or_init(|| eval_host_gate(start_decision()))
}

pub fn is_suppressed() -> bool {
    !host_gate().allowed()
}

const fn decision_str(decision: Decision) -> &'static str {
    match decision {
        Decision::Normal => "normal",
        Decision::Headless => "headless",
        Decision::HarnessWindowSuppressed => "harness_window_suppressed",
        Decision::ScratchRootSuppressed => "scratch_root_suppressed",
        Decision::OptedIn => "opted_in",
    }
}

/// Captures a read-only, privacy-safe snapshot of the updater's UI-thread state (zero disk I/O
/// once the host gate is initialized).
///
/// Explicitly omits feed URLs, `rolloutBucket`, raw error text, and filesystem paths.
pub fn diagnostic_snapshot(s: &dyn UpdaterHost) -> DiagnosticSnapshot {
    let gate = host_gate();
    let suppressed = !gate.allowed();
    let mut snap = DiagnosticSnapshot {
        phase: if suppressed {
            "disabled"
        } else {
            match s.updater().state {
                Lifecycle::Idle => "unstarted",
                Lifecycle::WaitingProfile => "waiting_profile",
                Lifecycle::Running { .. } => "starting",
            }
        },
        version: None,
        staging_version: None,
        stage: None,
        progress: None,
        bytes_downloaded: None,
        total_bytes: None,
        has_error: false,
        start_decision: gate.as_str(),
        suppressed,
        auto_check: crate::auto_check_enabled(),
        install_on_quit: crate::install_on_quit_enabled(),
        supports_install_on_quit: cfg!(any(target_os = "macos", windows)),
        custom_feed_configured: config::debug_feed().is_some(),
    };
    if let Some(service) = s.updater().service_ref() {
        let service = service.borrow();
        snap.supports_install_on_quit =
            cfg!(any(target_os = "macos", windows)) || service.supports_install_on_quit();
        let raw = service.snapshot();
        if !matches!(raw.state, View::Starting) {
            let view = view_state(&raw.state, raw, snap.supports_install_on_quit);
            snap.phase = view.phase;
            snap.version = view.version;
            snap.staging_version = view.staging_version;
            snap.stage = view.stage.map(rune_update::platform::StageStep::as_str);
            snap.progress = view.progress;
            snap.bytes_downloaded = view.bytes_downloaded;
            snap.total_bytes = view.total_bytes;
            snap.has_error = matches!(raw.state, View::Error(_));
        }
    }
    snap
}

pub(crate) fn disabled_view() -> StateView {
    let isolated = matches!(
        host_gate(),
        HostGate::Policy(Decision::HarnessWindowSuppressed | Decision::ScratchRootSuppressed)
    );
    StateView::plain("disabled", isolated.then(|| ISOLATED.to_owned()))
}

fn log_suppressed_once(gate: HostGate) {
    static LOGGED: AtomicBool = AtomicBool::new(false);
    let reason = match gate {
        HostGate::Policy(Decision::HarnessWindowSuppressed) => {
            "harness window (--harness-writes + RUNE_DIRS_ROOT); set OPENCODE_RUNE_ALLOW_HARNESS_UPDATES=1 or debug OPENCODE_RUNE_UPDATE_FEED to opt in"
        }
        HostGate::Policy(Decision::ScratchRootSuppressed) => {
            "scratch root (RUNE_DIRS_ROOT); set OPENCODE_RUNE_ALLOW_HARNESS_UPDATES=1 or debug OPENCODE_RUNE_UPDATE_FEED to opt in"
        }
        HostGate::PackageManaged => "package-managed install (Nix)",
        HostGate::EnvDisabled => "disabled via OPENCODE_DISABLE_AUTOUPDATE",
        HostGate::Policy(_) => return,
    };
    if !LOGGED.swap(true, Ordering::Relaxed) {
        opencode_kernel::diag_eprintln!("updater: off ({reason})");
    }
}

pub fn poll_owed(s: &mut dyn UpdaterHost) {
    if !matches!(s.updater().state, Lifecycle::WaitingProfile) {
        return;
    }
    let Some(holds_profile) = opencode_storage::holds_profile() else {
        return;
    };
    let allowed = host_gate().allowed();
    if matches!(
        step(
            &mut s.updater_mut().state,
            LifecycleEvent::ProfileDecided {
                allowed,
                holds_profile
            }
        ),
        LifecycleEffect::Attach
    ) {
        attach_service(s);
    }
}

pub fn start_if_packaged(s: &mut dyn UpdaterHost) {
    let gate = host_gate();
    let allowed = gate.allowed();
    if !allowed {
        log_suppressed_once(gate);
        return;
    }
    if matches!(s.updater().state, Lifecycle::Running { .. }) {
        return;
    }
    let holds_profile = opencode_storage::holds_profile();
    if holds_profile == Some(false) && matches!(s.updater().state, Lifecycle::Idle) {
        return;
    }
    if holds_profile.is_none() && matches!(s.updater().state, Lifecycle::WaitingProfile) {
        return;
    }
    if matches!(
        step(
            &mut s.updater_mut().state,
            LifecycleEvent::StartRequested {
                allowed,
                holds_profile
            }
        ),
        LifecycleEffect::Attach
    ) {
        attach_service(s);
    }
}

fn make_quit_requester() -> Option<QuitRequester> {
    let req = crate::registered_config()?.request_quit;
    Some(Arc::new(
        move |_attempt, reply: Box<dyn FnOnce(QuitDecision) + Send>| {
            let slot = Arc::new(Mutex::new(Some(reply)));
            let cb_slot = slot.clone();
            let started = req(Box::new(move |approved| {
                if approved {
                    set_handoff_consent(HandoffConsent::Approved);
                } else {
                    set_handoff_consent(HandoffConsent::Idle);
                }
                if let Some(done) = cb_slot.lock().ok().and_then(|mut g| g.take()) {
                    done(if approved {
                        QuitDecision::Approved
                    } else {
                        QuitDecision::Cancelled
                    });
                }
            }));
            if !started && let Some(done) = slot.lock().ok().and_then(|mut g| g.take()) {
                done(QuitDecision::Approved);
            }
        },
    ))
}

fn attach_service(s: &mut dyn UpdaterHost) {
    let waker = s.waker().map(wrap_wake);
    let shared = SHARED.with(|shared| shared.borrow().clone());
    let service = match shared {
        Some(service) => {
            if let Some(waker) = waker {
                service.borrow().add_waker(waker);
            }
            service
        }
        None => {
            let cfg = config::build_updater_config();
            let svc = UpdaterService::start(
                &cfg,
                Box::new(config_os::make_platform),
                Some(Arc::new(store::OpenCodeUpdateStore)),
                Some(Arc::new(config::OpenCodeUpdateHooks)),
                make_quit_requester(),
                waker,
            );
            let service = Rc::new(RefCell::new(svc));
            SHARED.with(|shared| *shared.borrow_mut() = Some(service.clone()));
            service
        }
    };
    WINDOWS.set(WINDOWS.get() + 1);
    let (version, channel, seen, progress_seen) = {
        let svc = service.borrow();
        (
            svc.snapshot().version.clone(),
            svc.snapshot().channel.clone(),
            svc.revision(),
            svc.progress_revision(),
        )
    };
    let updater = s.updater_mut();
    updater.version = version;
    updater.channel = channel;
    step(
        &mut updater.state,
        LifecycleEvent::Attached {
            service,
            seen,
            progress_seen,
        },
    );
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Polled {
    Unchanged,
    Progress,
    Changed,
}

pub fn poll(s: &mut dyn UpdaterHost, tx: &mut Tx) -> Polled {
    let Lifecycle::Running {
        service,
        seen,
        progress_seen,
    } = &s.updater().state
    else {
        if SHARED.with(|shared| shared.borrow().is_none()) {
            acknowledge_wake(WAKE_SEQ.load(Ordering::Acquire));
        }
        return Polled::Unchanged;
    };
    let (service, seen) = (service.clone(), *seen);
    let focused = s.app_focused();
    let (quit, relaunch, in_installing, revision, version) = {
        let mut service = service.borrow_mut();
        service.set_app_focused(focused);
        let polled_seq = WAKE_SEQ.load(Ordering::Acquire);
        service.poll();
        acknowledge_wake(polled_seq);
        let in_installing = matches!(service.snapshot().state, View::Installing(_));
        let progressed =
            progress_seen.replace(service.progress_revision()) != service.progress_revision();
        if service.revision() == seen && !service.handoff_quit() {
            if progressed {
                tx.animated();
                return Polled::Progress;
            }
            return Polled::Unchanged;
        }
        let relaunch = service.relaunches();
        (
            service.take_handoff_quit(),
            relaunch,
            in_installing,
            service.revision(),
            service.snapshot().version.clone(),
        )
    };
    {
        let updater = s.updater_mut();
        updater.version = version;
        step(&mut updater.state, LifecycleEvent::RevisionSeen(revision));
    }
    answer_waiting(&service);
    if let Some(err) = service.borrow_mut().take_apply_error() {
        s.toast_fail(opencode_i18n::t!("common.requestFailed").into(), err);
    }
    if quit {
        set_handoff_consent(HandoffConsent::Idle);
        crate::quit_timing::begin();
        HANDOFF_QUIT.store(true, Ordering::Release);
        #[cfg(target_os = "macos")]
        rune::fast_exit_hide_after_last(true);
        if relaunch {
            tx.relaunch();
        } else {
            tx.quit();
        }
    } else if take_stale_approved_consent(in_installing) {
        tx.cancel_quit();
    }
    tx.animated();
    Polled::Changed
}
