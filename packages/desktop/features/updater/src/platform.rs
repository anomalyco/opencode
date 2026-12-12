//! What the machine's platform effects run (Desktop's `platform.ts`): blocking, on the updater's
//! worker thread.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use super::machine::Target;

/// The step of staging an update the worker is at, reported to [`Platform::stage`]'s caller with
/// that step's bytes so far and total (`0, 0` while it can't say how far it is).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StagePhase {
    /// Downloading the release: a delta patch against the running build (`delta`) or the full
    /// archive.
    Downloading { delta: bool },
    /// Rebuilding the release from the running build and the delta patch.
    Patching,
    /// Unpacking the downloaded archive.
    Unpacking,
    /// Checking the staged release (signature, Gatekeeper, its first run).
    Verifying,
}

impl StagePhase {
    /// The contract's `UpdaterStage` name.
    pub fn as_str(self) -> &'static str {
        match self {
            StagePhase::Downloading { .. } => "downloading",
            StagePhase::Patching => "patching",
            StagePhase::Unpacking => "unpacking",
            StagePhase::Verifying => "verifying",
        }
    }

    /// Whether this step moves bytes over the network.
    pub fn downloads(self) -> bool {
        matches!(self, StagePhase::Downloading { .. })
    }
}

/// Hears staging's step and that step's bytes so far and total.
pub type Report<'a> = &'a dyn Fn(StagePhase, u64, u64);

pub trait Platform: Send + Sync + 'static {
    /// The running build's version, as the feed names releases.
    fn version(&self) -> &str;

    /// The release to install, `None` when the running build is current.
    fn check(&self) -> Result<Option<Target>, String>;

    /// Downloads, verifies and stages the release the last check found; `report` hears each step
    /// (download, patch or unpack, verification) and how far it is.
    fn stage(&self, report: Report<'_>) -> Result<(), String>;

    /// Hands off to the staged update; once this returns `Ok` the app must quit.
    fn install(&self) -> Result<(), String>;

    /// After `install`, the app starts the update itself by quitting and starting again
    /// (`Tx::relaunch`, the app menu's Restart), rather than the hand-off starting it (Windows'
    /// helper puts the update in place and restarts after the app exits, and macOS's detached
    /// helper waits for the app to exit before reopening the swapped bundle without `-n`).
    fn relaunches(&self) -> bool {
        false
    }

    /// Whether this platform install supports installing a staged update on quit (macOS, owned
    /// Windows installs, and writable Linux AppImages). Reflects platform capability, independent
    /// of whether the user opted in.
    fn supports_install_on_quit(&self) -> bool {
        false
    }

    /// Whether quitting with an update staged installs it on the way out (`opencode#66501`).
    fn installs_on_quit(&self) -> bool {
        false
    }

    /// The app quits with an update staged: install it on the way out, without starting again.
    fn install_on_quit(&self) {}

    /// Install as soon as an update is ready.
    fn auto_install(&self) -> bool {
        false
    }

    /// Whether [`Platform::external_install`] can open a release's download (`externalInstall`).
    fn external(&self) -> bool {
        false
    }

    /// Opens a [`Target::External`] release's download for the user to install.
    fn external_install(&self, _url: &str) -> Result<(), String> {
        Err("External installer is unavailable".into())
    }

    /// Direct download link to offer when an in-app stage or install fails (Linux).
    fn fallback_download_url(&self) -> Option<String> {
        None
    }

    /// Whether a staged update is still present after an install failure (false when a corrupt
    /// or tampered staged bundle was invalidated and deleted, so the machine leaves `Ready`).
    fn has_staged(&self) -> bool {
        true
    }

    /// An install error an out-of-process helper recorded since the last run, taken once.
    fn take_last_error(&self) -> Option<String> {
        None
    }
}

/// This build's updater, or `None` where none runs (a development build, a build without a
/// release feed, a bare `cargo` binary on macOS). On Linux, writable AppImages update in-app;
/// `.deb`, `.rpm`, and non-writable AppImages offer the direct download link.
pub fn make(exe: &Path, version: &str, build_channel: &str, updates: PathBuf) -> Option<Arc<dyn Platform>> {
    #[cfg(target_os = "macos")]
    {
        let _ = (version, build_channel);
        super::mac::platform(exe, updates).map(|p| Arc::new(p) as Arc<dyn Platform>)
    }
    #[cfg(windows)]
    {
        super::windows::platform(exe, version, build_channel, updates).map(|p| Arc::new(p) as Arc<dyn Platform>)
    }
    #[cfg(target_os = "linux")]
    {
        super::linux::platform(exe, version, build_channel, updates).map(|p| Arc::new(p) as Arc<dyn Platform>)
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    {
        let _ = (exe, version, build_channel, updates);
        None
    }
}