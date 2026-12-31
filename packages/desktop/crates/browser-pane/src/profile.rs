//! Where each app's engine keeps cookies, logins and site data.
//!
//! CEF lets one engine use a profile at a time, and the engine falls back to a throwaway profile
//! when its profile is locked. So each app (by executable path, like its socket) keeps its own
//! lasting profile. An app can choose another dir with `BrowserHost::set_profile_dir`, and
//! `OPENCODE_BROWSER_PROFILE` in the app's environment wins over both.

use std::ffi::OsString;
use std::fs::File;
use std::path::{Path, PathBuf};
use std::time::Duration;
use rune::time::Instant;

use crate::installer::exe_tag;

pub const PROFILE_ENV: &str = "OPENCODE_BROWSER_PROFILE";

/// How long a spawn waits for a held profile to free up: the engine from before per-app
/// engines stays up 15 s after its last app disconnects, holding the shared profile.
pub(crate) const UNLOCK_WAIT: Duration = Duration::from_secs(20);

/// The profile every app shared before each got its own; the engine's own default.
pub fn shared_profile_dir() -> PathBuf {
    try_shared_profile_dir().unwrap_or_else(|| crate::installer::fallback_dir().join("browser-profile"))
}

pub fn try_shared_profile_dir() -> Option<PathBuf> {
    Some(crate::installer::engine_dirs()?.state().join("browser-profile"))
}

/// The app's own lasting profile, tagged like its socket (`browser-profile-<tag>`).
pub fn profile_dir_for(root: &Path, exe: &Path) -> PathBuf {
    root.join(format!("browser-profile-{}", exe_tag(exe)))
}

/// The profile the engine gets: the environment's, then the app's choice, then its own.
pub(crate) fn resolve(env: Option<OsString>, chosen: Option<&Path>, exe: &Path) -> Option<PathBuf> {
    if let Some(dir) = env.filter(|d| !d.is_empty()) {
        return Some(PathBuf::from(dir));
    }
    if let Some(dir) = chosen {
        return Some(dir.to_owned());
    }
    Some(profile_dir_for(crate::installer::engine_dirs()?.state(), exe))
}

pub(crate) fn for_spawn(chosen: Option<&Path>) -> Option<PathBuf> {
    resolve(std::env::var_os(PROFILE_ENV), chosen, &profile_exe())
}

/// The path an app's profile and socket are tagged by: its executable, or on Linux its AppImage
/// file, since inside one the executable sits under a mount (`/tmp/.mount_<random>`) that is new
/// on every launch and would give each launch an empty profile and a new engine socket.
///
/// Checks `$APPDIR` against `current_exe()` so a non-AppImage binary launched from a shell inside
/// some other AppImage never inherits that AppImage's `$APPIMAGE` path.
pub(crate) fn profile_exe() -> PathBuf {
    let exe = std::env::current_exe().unwrap_or_default();
    #[cfg(target_os = "linux")]
    if let Some(image) = std::env::var_os("APPIMAGE").filter(|v| !v.is_empty())
        && let Some(appdir) = std::env::var_os("APPDIR").filter(|v| !v.is_empty())
    {
        let image = PathBuf::from(image);
        let appdir = PathBuf::from(appdir);
        let inside_appdir = appdir.is_absolute()
            && (exe.starts_with(&appdir) || appdir.canonicalize().is_ok_and(|dir| exe.starts_with(dir)));
        if image.is_absolute()
            && !image.as_os_str().as_encoded_bytes().contains(&0)
            && inside_appdir
        {
            return image;
        }
    }
    exe
}

/// Waits up to `timeout` for no engine to hold `dir`'s lock; true once it's free.
pub(crate) fn wait_until_free(dir: &Path, timeout: Duration) -> bool {
    let start = Instant::now();
    loop {
        if is_free(dir) {
            return true;
        }
        if start.elapsed() >= timeout {
            return false;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Whether no engine holds `dir/engine.lock` (the engine's `File::lock`: `flock` on Unix,
/// `LockFileEx` on Windows).
pub(crate) fn is_free(dir: &Path) -> bool {
    let Ok(file) = File::open(dir.join("engine.lock")) else {
        return true;
    };
    file.try_lock().is_ok()
}

/// Acquires and returns an exclusive non-blocking lock on `dir/engine.lock` (matching the engine's
/// `profile.rs`: `flock` on Unix, `LockFileEx` on Windows) so callers can hold it across a
/// read-modify-write of `Default/Preferences`. Returns `None` if another process holds the lock.
pub(crate) fn try_lock_exclusive(dir: &Path) -> Option<File> {
    if !dir.is_dir() {
        return None;
    }
    let file = File::options()
        .create(true)
        .truncate(false)
        .write(true)
        .open(dir.join("engine.lock"))
        .ok()?;
    file.try_lock().is_ok().then_some(file)
}
