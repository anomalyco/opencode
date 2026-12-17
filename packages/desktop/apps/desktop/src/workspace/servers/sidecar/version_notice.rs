//! Detects when the adopted shared local OpenCode background service (`service.json` /
//! `/api/info`) runs a different version than the app's bundled CLI, and drives a non-spammy,
//! deduplicated per-window toast with a direct "Restart local server" action.
//!
//! Two explicit state machines separate process-wide service observations ([`GlobalState`]) from
//! per-window toast presentation ([`WindowState`]), stored in `opencode_kernel::StateSlots`
//! ([`VERSION_NOTICE`]) with zero fields added to `crate::App`.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_i18n::t;
use opencode_kit::servers::ServerKey;
use rune::{LiveRegion, Tx};

use crate::App;
use crate::status_toast::{self, DesktopToastAction, Entry, ToastButton, ToastHost};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum CliChannel {
    Dev,
    Beta,
    Release,
}

fn contains_ascii_ci(haystack: &str, needle: &str) -> bool {
    let h = haystack.as_bytes();
    let n = needle.as_bytes();
    !n.is_empty() && n.len() <= h.len() && h.windows(n.len()).any(|w| w.eq_ignore_ascii_case(n))
}

/// Classifies a CLI version string (`0.0.0-dev-1430`, `2.5.1-beta.1`, `2.5.1`, `local`) into its
/// channel for user-facing mismatch copy.
fn classify_channel(version: &str) -> CliChannel {
    let v = version.trim();
    let v = v.strip_prefix('v').or_else(|| v.strip_prefix('V')).unwrap_or(v);
    if v.eq_ignore_ascii_case("local")
        || contains_ascii_ci(v, "-dev")
        || contains_ascii_ci(v, "-pr-")
        || contains_ascii_ci(v, "-canary")
        || contains_ascii_ci(v, "-nightly")
    {
        CliChannel::Dev
    } else if contains_ascii_ci(v, "-beta")
        || contains_ascii_ci(v, "-alpha")
        || contains_ascii_ci(v, "-rc")
    {
        CliChannel::Beta
    } else {
        CliChannel::Release
    }
}

fn channel_label(channel: CliChannel) -> &'static str {
    match channel {
        CliChannel::Dev => t!("rune.sidecar.channel.dev"),
        CliChannel::Beta => t!("rune.sidecar.channel.beta"),
        CliChannel::Release => t!("rune.sidecar.channel.release"),
    }
}

/// Identity of an observed running local background service.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct AdoptedService {
    pub(super) pid: Option<u32>,
    pub(super) version: String,
}

/// True when two observations describe the same adopted service process/version. A `None` PID
/// matches any PID for the same version so probes that omit PID never double-fire notices.
fn same_adopted(a: &AdoptedService, b: &AdoptedService) -> bool {
    if a.version != b.version {
        return false;
    }
    match (a.pid, b.pid) {
        (Some(x), Some(y)) => x == y,
        _ => true,
    }
}

/// Canonical internal error returned when a user-triggered restart finds no bundled CLI.
pub(super) const ERR_NO_BUNDLED: &str = "No bundled OpenCode CLI is available to restart.";

/// Typed restart failure mapped onto localized toast descriptions at render time.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RestartError {
    NoBundled,
    TimedOut,
    StartFailed,
    StopFailed,
    IncompatibleProtocol,
    CliNotFound,
    Detail(String),
}

pub(super) fn classify_restart_error(error: &str) -> RestartError {
    let trimmed = error.trim();
    if trimmed == ERR_NO_BUNDLED {
        RestartError::NoBundled
    } else if super::service::is_timed_out_error(trimmed) {
        RestartError::TimedOut
    } else if trimmed == super::service::ERR_START_FAILED {
        RestartError::StartFailed
    } else if trimmed == super::service::ERR_INCOMPATIBLE_PROTOCOL {
        RestartError::IncompatibleProtocol
    } else if trimmed == super::cli::ERR_CLI_NOT_FOUND {
        RestartError::CliNotFound
    } else if trimmed.starts_with("Server process ") && trimmed.ends_with(" is still running") {
        RestartError::StopFailed
    } else {
        RestartError::Detail(trimmed.to_owned())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum MismatchPhase {
    Detected,
    Restarting,
    Failed { error: RestartError },
}

/// Process-wide version-mismatch state shared across every desktop window.
#[derive(Clone, Debug, PartialEq, Eq)]
enum GlobalState {
    Matched,
    Mismatch {
        adopted: AdoptedService,
        bundled: String,
        phase: MismatchPhase,
    },
    /// User-triggered restart succeeded onto `version`; `seq` uniquely identifies the restart.
    Restarted {
        version: String,
        seq: u64,
    },
}

enum GlobalEvent {
    Observed { adopted: AdoptedService, bundled: Option<String> },
    RestartRequested,
    RestartFailed { error: RestartError },
    Disabled,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct GlobalTransition {
    changed: bool,
    start_restart: bool,
}

fn step_global(state: &mut GlobalState, next_seq: &mut u64, event: GlobalEvent) -> GlobalTransition {
    match event {
        GlobalEvent::Disabled => {
            let changed = !matches!(state, GlobalState::Matched);
            *state = GlobalState::Matched;
            GlobalTransition { changed, start_restart: false }
        }
        GlobalEvent::Observed { mut adopted, bundled } => {
            let running_ver = adopted.version.trim();
            if running_ver.is_empty() {
                return GlobalTransition::default();
            }
            if running_ver.len() != adopted.version.len() {
                let trimmed = running_ver.to_owned();
                adopted.version = trimmed;
            }
            let Some(bundled_ver) = bundled.as_deref().map(str::trim).filter(|v| !v.is_empty()) else {
                let changed = matches!(state, GlobalState::Mismatch { .. });
                if changed {
                    *state = GlobalState::Matched;
                }
                return GlobalTransition { changed, start_restart: false };
            };
            if adopted.version == bundled_ver {
                let next = match state {
                    GlobalState::Mismatch { phase: MismatchPhase::Restarting, .. } => {
                        *next_seq = next_seq.wrapping_add(1);
                        Some(GlobalState::Restarted { version: adopted.version, seq: *next_seq })
                    }
                    GlobalState::Mismatch { .. } => Some(GlobalState::Matched),
                    GlobalState::Matched | GlobalState::Restarted { .. } => None,
                };
                if let Some(next) = next {
                    *state = next;
                    return GlobalTransition { changed: true, start_restart: false };
                }
                return GlobalTransition::default();
            }
            match state {
                GlobalState::Mismatch { adopted: prev, bundled: prev_bundled, phase } => {
                    if *phase == MismatchPhase::Restarting {
                        // A restart into the bundled CLI is already in flight; ignore stale
                        // mismatched health probes from the service being replaced.
                        return GlobalTransition::default();
                    }
                    if same_adopted(prev, &adopted) && prev_bundled.as_str() == bundled_ver {
                        if prev.pid.is_none() && adopted.pid.is_some() {
                            prev.pid = adopted.pid;
                        }
                        return GlobalTransition::default();
                    }
                    *state = GlobalState::Mismatch {
                        adopted,
                        bundled: bundled_ver.to_owned(),
                        phase: MismatchPhase::Detected,
                    };
                    GlobalTransition { changed: true, start_restart: false }
                }
                GlobalState::Matched | GlobalState::Restarted { .. } => {
                    *state = GlobalState::Mismatch {
                        adopted,
                        bundled: bundled_ver.to_owned(),
                        phase: MismatchPhase::Detected,
                    };
                    GlobalTransition { changed: true, start_restart: false }
                }
            }
        }
        GlobalEvent::RestartRequested => match state {
            GlobalState::Mismatch { phase, .. }
                if matches!(phase, MismatchPhase::Detected | MismatchPhase::Failed { .. }) =>
            {
                *phase = MismatchPhase::Restarting;
                GlobalTransition { changed: true, start_restart: true }
            }
            _ => GlobalTransition::default(),
        },
        GlobalEvent::RestartFailed { error } => match state {
            GlobalState::Mismatch { phase: phase @ MismatchPhase::Restarting, .. } => {
                *phase = MismatchPhase::Failed { error };
                GlobalTransition { changed: true, start_restart: false }
            }
            _ => GlobalTransition::default(),
        },
    }
}

struct SharedNotice {
    state: GlobalState,
    restart_seq: u64,
    /// Monotonic token bumped inside `SHARED` whenever a sidecar publish, user restart request,
    /// restart failure, or disable changes the active local service lifecycle. Health probes
    /// capture this token before probing and pass it into [`observe`] so the generation match check
    /// runs atomically under `SHARED`.
    service_gen: u64,
    retry_notice: Option<super::service::RetryNotice>,
}

static SHARED: Mutex<SharedNotice> = Mutex::new(SharedNotice {
    state: GlobalState::Matched,
    restart_seq: 0,
    service_gen: 0,
    retry_notice: None,
});
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn bump_generation() -> u64 {
    GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1)
}

pub(super) fn service_gen() -> u64 {
    SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner).service_gen
}

pub(super) fn observe(
    adopted: AdoptedService,
    bundled: Option<String>,
    expected_gen: Option<u64>,
) -> (bool, u64) {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shared = &mut *guard;
    if expected_gen.is_some_and(|expected| shared.service_gen != expected) {
        return (false, shared.service_gen);
    }
    let tr = step_global(&mut shared.state, &mut shared.restart_seq, GlobalEvent::Observed { adopted, bundled });
    if tr.changed {
        bump_generation();
    }
    (tr.changed, shared.service_gen)
}

pub(super) fn on_published(observed: Option<(AdoptedService, Option<String>)>) -> (bool, u64) {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shared = &mut *guard;
    shared.retry_notice = None;
    shared.service_gen = shared.service_gen.wrapping_add(1);
    let service_gen = shared.service_gen;
    let Some((adopted, bundled)) = observed else {
        return (false, service_gen);
    };
    let tr = step_global(&mut shared.state, &mut shared.restart_seq, GlobalEvent::Observed { adopted, bundled });
    if tr.changed {
        bump_generation();
    }
    (tr.changed, service_gen)
}

pub(super) fn on_restart_failed(error: RestartError) -> (bool, u64) {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shared = &mut *guard;
    let tr = step_global(&mut shared.state, &mut shared.restart_seq, GlobalEvent::RestartFailed { error });
    if tr.changed {
        shared.service_gen = shared.service_gen.wrapping_add(1);
        bump_generation();
    }
    (tr.changed, shared.service_gen)
}

pub(super) fn on_disabled() -> bool {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let shared = &mut *guard;
    shared.retry_notice = None;
    shared.service_gen = shared.service_gen.wrapping_add(1);
    let tr = step_global(&mut shared.state, &mut shared.restart_seq, GlobalEvent::Disabled);
    if tr.changed {
        bump_generation();
    }
    tr.changed
}

pub(super) fn set_retry_notice(notice: super::service::RetryNotice) {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retry_notice = Some(notice);
    bump_generation();
}

pub(super) fn clear_retry_notice() {
    let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    guard.retry_notice = None;
}

/// Per-window presentation state for the version-mismatch toast.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
enum WindowState {
    #[default]
    Idle,
    ShowingMismatch {
        adopted: AdoptedService,
        toast_id: u64,
        phase: MismatchPhase,
    },
    Dismissed {
        adopted: AdoptedService,
    },
    AnnouncedRestart {
        seq: u64,
    },
}

/// Per-window slot payload pairing [`WindowState`] with the last observed process-wide generation.
#[derive(Default)]
pub(crate) struct WindowNotice {
    state: WindowState,
    seen_generation: u64,
}

/// Per-window kernel state slot registered in `crate::kernel` (zero fields on `App`).
pub(crate) static VERSION_NOTICE: opencode_kernel::Slot<RefCell<WindowNotice>> =
    opencode_kernel::Slot::new();

enum WindowEvent<'a> {
    Sync(&'a GlobalState),
    ToastBound { id: u64 },
    ToastClosed { id: u64 },
}

enum WindowEffect {
    None,
    ShowMismatch { adopted: AdoptedService, bundled: String, phase: MismatchPhase },
    UpdateMismatch { toast_id: u64, adopted: AdoptedService, bundled: String, phase: MismatchPhase },
    ShowRestarted { toast_id: u64, version: String },
    Dismiss { toast_id: u64 },
}

fn step_window(state: &mut WindowState, event: WindowEvent<'_>) -> WindowEffect {
    match event {
        WindowEvent::ToastBound { id } => {
            if let WindowState::ShowingMismatch { toast_id, .. } = state {
                *toast_id = id;
            }
            WindowEffect::None
        }
        WindowEvent::ToastClosed { id } => {
            if let WindowState::ShowingMismatch { adopted, toast_id, .. } = state
                && *toast_id == id
            {
                let adopted = adopted.clone();
                *state = WindowState::Dismissed { adopted };
            }
            WindowEffect::None
        }
        WindowEvent::Sync(global) => match global {
            GlobalState::Matched => match std::mem::replace(state, WindowState::Idle) {
                WindowState::ShowingMismatch { toast_id, .. } => WindowEffect::Dismiss { toast_id },
                WindowState::Idle | WindowState::Dismissed { .. } | WindowState::AnnouncedRestart { .. } => {
                    WindowEffect::None
                }
            },
            GlobalState::Restarted { version, seq } => {
                if matches!(state, WindowState::AnnouncedRestart { seq: prev } if *prev == *seq) {
                    return WindowEffect::None;
                }
                match std::mem::replace(state, WindowState::AnnouncedRestart { seq: *seq }) {
                    WindowState::ShowingMismatch { toast_id, phase: MismatchPhase::Restarting, .. } => {
                        WindowEffect::ShowRestarted { toast_id, version: version.clone() }
                    }
                    WindowState::ShowingMismatch { toast_id, .. } => WindowEffect::Dismiss { toast_id },
                    WindowState::Idle | WindowState::Dismissed { .. } | WindowState::AnnouncedRestart { .. } => {
                        WindowEffect::None
                    }
                }
            }
            GlobalState::Mismatch { adopted, bundled, phase } => match state {
                WindowState::Idle | WindowState::AnnouncedRestart { .. } => {
                    *state = WindowState::ShowingMismatch {
                        adopted: adopted.clone(),
                        toast_id: 0,
                        phase: phase.clone(),
                    };
                    WindowEffect::ShowMismatch {
                        adopted: adopted.clone(),
                        bundled: bundled.clone(),
                        phase: phase.clone(),
                    }
                }
                WindowState::Dismissed { adopted: prev } => {
                    if same_adopted(prev, adopted) {
                        if prev.pid.is_none() && adopted.pid.is_some() {
                            prev.pid = adopted.pid;
                        }
                        return WindowEffect::None;
                    }
                    *state = WindowState::ShowingMismatch {
                        adopted: adopted.clone(),
                        toast_id: 0,
                        phase: phase.clone(),
                    };
                    WindowEffect::ShowMismatch {
                        adopted: adopted.clone(),
                        bundled: bundled.clone(),
                        phase: phase.clone(),
                    }
                }
                WindowState::ShowingMismatch { adopted: prev, toast_id, phase: prev_phase } => {
                    let same = same_adopted(prev, adopted);
                    if same {
                        if prev.pid.is_none() && adopted.pid.is_some() {
                            prev.pid = adopted.pid;
                        }
                        if *prev_phase == *phase {
                            return WindowEffect::None;
                        }
                    } else {
                        *prev = adopted.clone();
                    }
                    *prev_phase = phase.clone();
                    WindowEffect::UpdateMismatch {
                        toast_id: *toast_id,
                        adopted: adopted.clone(),
                        bundled: bundled.clone(),
                        phase: phase.clone(),
                    }
                }
            },
        },
    }
}

/// Transitions into the restarting state and updates this window's toast in place. Returns `true`
/// when the caller should spawn the bundled CLI restart worker.
pub(super) fn restart_from_toast(s: &mut App, tx: &mut Tx) -> bool {
    let (start_restart, snapshot, generation) = {
        let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared = &mut *guard;
        let tr = step_global(&mut shared.state, &mut shared.restart_seq, GlobalEvent::RestartRequested);
        if tr.start_restart {
            shared.service_gen = shared.service_gen.wrapping_add(1);
        }
        let generation = if tr.changed { bump_generation() } else { GENERATION.load(Ordering::Acquire) };
        (tr.start_restart, shared.state.clone(), generation)
    };
    sync_window(s, tx, &snapshot, generation);
    start_restart
}

/// Surfaces any pending sidecar retry notice or version-mismatch toast transition in this window.
pub(super) fn poll(s: &mut App, tx: &mut Tx, managed: bool) {
    let generation = GENERATION.load(Ordering::Acquire);
    let needs = {
        let Some(cell) = s.kernel.slots.try_untracked(&VERSION_NOTICE) else { return };
        let slot = cell.borrow();
        if !managed { !matches!(slot.state, WindowState::Idle) } else { slot.seen_generation != generation }
    };
    if !needs {
        return;
    }
    if !managed {
        sync_window(s, tx, &GlobalState::Matched, generation);
        return;
    }
    let (retry_notice, snapshot) = {
        let mut guard = SHARED.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let shared = &mut *guard;
        (shared.retry_notice.take(), shared.state.clone())
    };
    if let Some(notice) = retry_notice {
        let description = match notice {
            super::service::RetryNotice::Competing => t!("rune.sidecar.competing").to_owned(),
            super::service::RetryNotice::Startup { attempt } => t!("rune.sidecar.retrying", attempt = attempt),
        };
        status_toast::say(s, t!("rune.sidecar.restarting.title"), description);
    }
    sync_window(s, tx, &snapshot, generation);
}

/// Records that toast `id` closed in this window so a dismissed mismatch stays quiet until the
/// adopted service changes or restarts back onto the bundled version.
pub(super) fn toast_closed(s: &mut App, id: u64) {
    let Some(cell) = s.kernel.slots.try_untracked(&VERSION_NOTICE) else {
        return;
    };
    let is_ours = matches!(
        &cell.borrow().state,
        WindowState::ShowingMismatch { toast_id, .. } if *toast_id == id
    );
    if is_ours {
        let mut slot = cell.borrow_mut();
        let _ = step_window(&mut slot.state, WindowEvent::ToastClosed { id });
    }
}

fn bind_toast(s: &App, id: u64) {
    if let Some(cell) = s.kernel.slots.try_untracked(&VERSION_NOTICE) {
        let mut slot = cell.borrow_mut();
        let _ = step_window(&mut slot.state, WindowEvent::ToastBound { id });
    }
}

fn restart_button() -> ToastButton<DesktopToastAction> {
    ToastButton::primary(
        t!("rune.sidecar.versionMismatch.restart"),
        DesktopToastAction::RestartLocalServer,
    )
    .with_key("toast-restart-local-server")
}

fn sanitize_detail(raw: &str) -> String {
    let line = raw.lines().map(str::trim).find(|l| !l.is_empty()).unwrap_or_default();
    let line = match line.rfind(" (os error ") {
        Some(i) if line.ends_with(')') => line[..i].trim_end(),
        _ => line,
    };
    const MAX_CHARS: usize = 160;
    let mut chars = line.chars();
    let prefix: String = chars.by_ref().take(MAX_CHARS).collect();
    if chars.next().is_some() {
        format!("{}…", prefix.trim_end())
    } else {
        prefix
    }
}

fn restart_error_description(error: &RestartError) -> String {
    match error {
        RestartError::NoBundled => t!("rune.sidecar.restartFailed.noBundled").to_owned(),
        RestartError::TimedOut => t!("rune.sidecar.restartFailed.timeout").to_owned(),
        RestartError::StartFailed => t!("rune.sidecar.restartFailed.startFailed").to_owned(),
        RestartError::StopFailed => t!("rune.sidecar.restartFailed.stopFailed").to_owned(),
        RestartError::IncompatibleProtocol => t!("rune.sidecar.restartFailed.incompatible").to_owned(),
        RestartError::CliNotFound => t!("rune.sidecar.restartFailed.cliNotFound").to_owned(),
        RestartError::Detail(raw) => {
            let why = sanitize_detail(raw);
            if why.is_empty() {
                t!("rune.sidecar.restartFailed.startFailed").to_owned()
            } else {
                t!("rune.sidecar.restartFailed.detail", why = why)
            }
        }
    }
}

fn mismatch_entry(adopted: &AdoptedService, bundled: &str, phase: &MismatchPhase) -> Entry {
    match phase {
        MismatchPhase::Detected => {
            let running_ch = classify_channel(&adopted.version);
            let bundled_ch = classify_channel(bundled);
            let channel = channel_label(running_ch);
            let description = if bundled_ch == CliChannel::Dev && running_ch != CliChannel::Dev {
                t!(
                    "rune.sidecar.versionMismatch.codemodeUnavailable",
                    version = adopted.version,
                    channel = channel,
                )
            } else {
                t!(
                    "rune.sidecar.versionMismatch.description",
                    version = adopted.version,
                    channel = channel,
                    bundled = bundled,
                )
            };
            Entry {
                icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION),
                buttons: vec![restart_button()],
                ..Entry::new(t!("rune.sidecar.versionMismatch.title"), Some(description), true)
            }
        }
        MismatchPhase::Restarting => {
            let description = t!("rune.sidecar.restarting.description", version = bundled);
            Entry {
                loading: true,
                ..Entry::new(t!("rune.sidecar.restarting.title"), Some(description), true)
            }
        }
        MismatchPhase::Failed { error } => {
            let description = restart_error_description(error);
            Entry {
                icon: Some(&rune_theme_opencode::icons::CIRCLE_EXCLAMATION),
                buttons: vec![restart_button()],
                ..Entry::new(t!("rune.sidecar.restartFailed.title"), Some(description), true)
            }
        }
    }
}

fn restarted_entry(version: &str) -> Entry {
    let description = t!("rune.sidecar.restarted.description", version = version);
    Entry {
        icon: Some(&rune_theme_opencode::icons::CIRCLE_CHECK),
        ..Entry::new(t!("rune.sidecar.restarted.title"), Some(description), false)
    }
}

fn record_status(s: &mut App, entry: &Entry) {
    let summary = match entry.description.as_deref() {
        Some(d) if !d.is_empty() => format!("{}: {d}", entry.title),
        _ => entry.title.clone(),
    };
    *s.diag.status = summary;
}

fn toast_words(entry: &Entry) -> String {
    match entry.description.as_deref() {
        Some(d) if !d.is_empty() => format!("{}. {d}", entry.title),
        _ => entry.title.clone(),
    }
}

fn sync_window(s: &mut App, tx: &mut Tx, global: &GlobalState, generation: u64) {
    let effect = {
        let Some(cell) = s.kernel.slots.try_untracked(&VERSION_NOTICE) else { return };
        let mut slot = cell.borrow_mut();
        slot.seen_generation = generation;
        step_window(&mut slot.state, WindowEvent::Sync(global))
    };
    match effect {
        WindowEffect::None => {}
        WindowEffect::ShowMismatch { adopted, bundled, phase } => {
            let urgent = matches!(phase, MismatchPhase::Failed { .. });
            let entry = mismatch_entry(&adopted, &bundled, &phase);
            record_status(s, &entry);
            let id = status_toast::show(s, entry, None);
            if urgent {
                ToastHost::announce_urgent(s);
            }
            bind_toast(s, id);
            tx.animated();
        }
        WindowEffect::UpdateMismatch { toast_id, adopted, bundled, phase } => {
            let urgent = matches!(phase, MismatchPhase::Failed { .. });
            let entry = mismatch_entry(&adopted, &bundled, &phase);
            let words = toast_words(&entry);
            if toast_id != 0 && status_toast::update_id(s, toast_id, entry.clone(), None) {
                ToastHost::announce(s, words, LiveRegion::Polite);
                if urgent {
                    ToastHost::announce_urgent(s);
                }
            } else {
                record_status(s, &entry);
                let id = status_toast::show(s, entry, None);
                if urgent {
                    ToastHost::announce_urgent(s);
                }
                bind_toast(s, id);
            }
            tx.animated();
        }
        WindowEffect::ShowRestarted { toast_id, version } => {
            let entry = restarted_entry(&version);
            let words = toast_words(&entry);
            if toast_id != 0
                && status_toast::update_id(s, toast_id, entry.clone(), Some(status_toast::DURATION))
            {
                ToastHost::announce(s, words, LiveRegion::Polite);
            } else {
                record_status(s, &entry);
                let _ = status_toast::show(s, entry, Some(status_toast::DURATION));
            }
            opencode_kit::client::Server::wake_reconnects();
            crate::servers::health::nudge(s, &ServerKey::sidecar(), tx);
            tx.animated();
        }
        WindowEffect::Dismiss { toast_id } => {
            if toast_id != 0 {
                status_toast::dismiss_id(s, toast_id);
                tx.animated();
            }
        }
    }
}
