//! Per-window updater lifecycle state machine and host-agnostic `StateView` projection.

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use rune_update::machine::View;
use rune_update::platform::StageStep;
use rune_update::service::{Snapshot, UpdaterService};

/// Read-only, privacy-safe UI-thread snapshot of updater state for diagnostic exports.
///
/// Explicitly omits feed URLs, `rolloutBucket`, raw error text, and filesystem paths.
#[derive(Clone, Debug)]
pub struct DiagnosticSnapshot {
    pub phase: &'static str,
    pub version: Option<String>,
    pub staging_version: Option<String>,
    pub stage: Option<&'static str>,
    pub progress: Option<f64>,
    pub bytes_downloaded: Option<u64>,
    pub total_bytes: Option<u64>,
    pub has_error: bool,
    pub start_decision: &'static str,
    pub suppressed: bool,
    pub auto_check: bool,
    pub install_on_quit: bool,
    pub supports_install_on_quit: bool,
    pub custom_feed_configured: bool,
}

/// Host-agnostic snapshot of the updater's state (`UpdaterState` in the plugin contract).
#[derive(Clone, Debug)]
pub struct StateView {
    pub phase: &'static str,
    pub version: Option<String>,
    pub progress: Option<f64>,
    pub error: Option<String>,
    pub stage: Option<StageStep>,
    pub bytes_downloaded: Option<u64>,
    pub total_bytes: Option<u64>,
    pub staging_version: Option<String>,
    pub supports_install_on_quit: bool,
}

impl StateView {
    pub(crate) fn plain(phase: &'static str, error: Option<String>) -> Self {
        Self {
            phase,
            version: None,
            progress: None,
            error,
            stage: None,
            bytes_downloaded: None,
            total_bytes: None,
            staging_version: None,
            supports_install_on_quit: cfg!(any(target_os = "macos", windows)),
        }
    }
}

pub(crate) const NO_UPDATER: &str = "No updater runs in this build";

pub(crate) fn view_state(
    view: &View,
    snapshot: &Snapshot,
    supports_install_on_quit: bool,
) -> StateView {
    let (phase, version, error) = match view {
        View::Starting => ("error", None, Some(NO_UPDATER)),
        View::Disabled => ("disabled", None, None),
        View::Idle => ("idle", None, None),
        View::Checking => ("checking", None, None),
        View::Downloading(v) => ("downloading", Some(v), None),
        View::UpToDate => ("up-to-date", None, None),
        View::Installed(v) => ("installed", Some(v), None),
        View::Ready(v) => ("ready", Some(v), None),
        View::DownloadRequired(v) => ("download-required", Some(v), None),
        View::Installing(v) => ("installing", Some(v), None),
        View::Error(e) => ("error", None, Some(e.as_str())),
    };
    let staging = snapshot.progress;
    let downloads = staging.filter(|p| p.step.downloads() && p.total > 0);
    StateView {
        phase,
        version: version.cloned(),
        progress: staging.and_then(|p| p.fraction()),
        error: error.map(str::to_owned),
        stage: staging.map(|p| p.step),
        bytes_downloaded: downloads.map(|p| p.downloaded),
        total_bytes: downloads.map(|p| p.total),
        staging_version: snapshot.staging.clone(),
        supports_install_on_quit,
    }
}

/// Per-window updater lifecycle state machine.
#[derive(Default)]
pub(crate) enum Lifecycle {
    #[default]
    Idle,
    WaitingProfile,
    Running {
        service: Rc<RefCell<UpdaterService>>,
        seen: u64,
        progress_seen: Cell<u64>,
    },
}

pub(crate) enum LifecycleEvent {
    StartRequested {
        allowed: bool,
        holds_profile: Option<bool>,
    },
    ProfileDecided {
        allowed: bool,
        holds_profile: bool,
    },
    Attached {
        service: Rc<RefCell<UpdaterService>>,
        seen: u64,
        progress_seen: u64,
    },
    RevisionSeen(u64),
    Closing,
}

pub(crate) enum LifecycleEffect {
    None,
    Attach,
    Detach(Rc<RefCell<UpdaterService>>),
}

pub(crate) fn step(state: &mut Lifecycle, event: LifecycleEvent) -> LifecycleEffect {
    match (std::mem::replace(state, Lifecycle::Idle), event) {
        (
            Lifecycle::Idle | Lifecycle::WaitingProfile,
            LifecycleEvent::StartRequested {
                allowed: true,
                holds_profile: Some(true),
            },
        ) => LifecycleEffect::Attach,
        (
            Lifecycle::Idle | Lifecycle::WaitingProfile,
            LifecycleEvent::StartRequested {
                allowed: true,
                holds_profile: None,
            },
        ) => {
            *state = Lifecycle::WaitingProfile;
            LifecycleEffect::None
        }
        (
            Lifecycle::WaitingProfile,
            LifecycleEvent::StartRequested {
                holds_profile: Some(false),
                ..
            },
        ) => LifecycleEffect::None,
        (
            Lifecycle::WaitingProfile,
            LifecycleEvent::ProfileDecided {
                allowed: true,
                holds_profile: true,
            },
        ) => LifecycleEffect::Attach,
        (Lifecycle::WaitingProfile, LifecycleEvent::ProfileDecided { .. }) => LifecycleEffect::None,
        (
            Lifecycle::Idle,
            LifecycleEvent::Attached {
                service,
                seen,
                progress_seen,
            },
        ) => {
            *state = Lifecycle::Running {
                service,
                seen,
                progress_seen: Cell::new(progress_seen),
            };
            LifecycleEffect::None
        }
        (
            Lifecycle::Running {
                service,
                progress_seen,
                ..
            },
            LifecycleEvent::RevisionSeen(seen),
        ) => {
            *state = Lifecycle::Running {
                service,
                seen,
                progress_seen,
            };
            LifecycleEffect::None
        }
        (Lifecycle::Running { service, .. }, LifecycleEvent::Closing) => {
            LifecycleEffect::Detach(service)
        }
        (Lifecycle::WaitingProfile, LifecycleEvent::Closing) => LifecycleEffect::None,
        (prev, _) => {
            *state = prev;
            LifecycleEffect::None
        }
    }
}
