//! `HARNESS_OPEN_EXTERNAL_LOG`: a proof run records every external open here instead of making it
//! (a web or mail link, an app link, a reveal in the file manager, an Open in launch, Hex, the
//! system's microphone page), so a scripted run never opens anything on the person's desktop.
//! Off unless the app turned it on at launch ([`configure`]).

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
mod path;

#[cfg(target_arch = "wasm32")]
mod wasm {
    use std::ffi::OsStr;
    use std::path::{Path, PathBuf};

    /// What [`recording`] decided.
    #[derive(Clone, Debug, PartialEq, Eq)]
    pub enum Recording {
        /// The run did not ask: external opens happen as in a normal launch.
        Off,
        /// Unused on `wasm32`; kept for cross-target API parity with native builds.
        On { log: Option<PathBuf> },
    }

    /// Always off on `wasm32` (browser builds have no host filesystem proof log).
    #[inline]
    pub fn recording(_env: Option<&OsStr>, _anywhere: bool, _root: Option<&Path>) -> Recording {
        Recording::Off
    }

    /// No-op on `wasm32` (browser builds have no host filesystem proof log).
    #[inline]
    pub fn configure(_anywhere: bool, _root: Option<&Path>) {}

    /// Always returns `false` on `wasm32` so external opens proceed directly and `std::fs`
    /// logging is stripped by LTO.
    #[inline]
    pub fn record(_kind: &str, _fields: &[(&str, &str)]) -> bool {
        false
    }
}

#[cfg(target_arch = "wasm32")]
pub use wasm::{Recording, configure, record, recording};

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use std::ffi::OsString;
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};

    use serde_json::json;

    use super::path::{real_root, safe_log};
    pub use super::path::{Recording, recording};

    /// Where lines go once recording is on.
    enum Target {
        /// A debug build or a headless run: the path as given.
        Anywhere(PathBuf),
        /// A harness window: the given path checked against the root's real path, resolved once at
        /// launch (`None` when it could not be: every line is dropped).
        Rooted { env: OsString, root: Option<PathBuf> },
    }

    static TARGET: OnceLock<Target> = OnceLock::new();
    static SAID_NO_LOG: AtomicBool = AtomicBool::new(false);

    /// Turns recording on for this process, once at launch, when the run asks for it
    /// (`HARNESS_OPEN_EXTERNAL_LOG` set): `anywhere` for a debug build or a headless driver run,
    /// else only with `root`, the folder a `--harness-writes` run roots every write under
    /// ([`recording`]).
    pub fn configure(anywhere: bool, root: Option<&Path>) {
        let Some(env) = std::env::var_os("HARNESS_OPEN_EXTERNAL_LOG") else {
            return;
        };
        let Recording::On { log } = recording(Some(&env), anywhere, root) else {
            return;
        };
        if log.is_none() {
            say_no_log();
        }
        let target = if anywhere { Target::Anywhere(PathBuf::from(env)) } else { Target::Rooted { env, root: root.and_then(real_root) } };
        drop(TARGET.set(target));
    }

    /// Appends `{pid, kind, <fields>}` to the log and returns true, or returns false when recording
    /// is off and the caller makes the real open. Once on, it stays on: the log's place is checked
    /// again at every write against the root resolved at launch, so a link made inside the root, or
    /// the root itself replaced by one, cannot carry a line out of it; with no safe place left the
    /// line is dropped and still nothing opens.
    pub fn record(kind: &str, fields: &[(&str, &str)]) -> bool {
        let Some(target) = TARGET.get() else {
            return false;
        };
        let log = match target {
            Target::Anywhere(log) => Some(log.clone()),
            Target::Rooted { env, root } => root.as_deref().and_then(|root| safe_log(Path::new(env), root)),
        };
        let Some(log) = log else {
            say_no_log();
            return true;
        };
        if let Some(parent) = log.parent() {
            drop(std::fs::create_dir_all(parent));
        }
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(&log) {
            let mut entry = json!({ "pid": std::process::id(), "kind": kind });
            for (k, v) in fields {
                entry[*k] = json!(v);
            }
            // One write per line, so lines from several processes never interleave.
            drop(f.write_all(format!("{entry}\n").as_bytes()));
        }
        true
    }

    fn say_no_log() {
        if !SAID_NO_LOG.swap(true, Ordering::Relaxed) {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("harness open log: recording is on but has no safe log path inside the run's root; external opens are dropped\n")).ok();
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub use native::{Recording, configure, record, recording};

/// Opens `url` in the system's browser or mail app (`Tx::open_url`), or records it instead when
/// recording is on. Every external link in the app goes through here, so none can skip the record.
#[allow(clippy::disallowed_methods)]
pub fn open_url(tx: &mut rune::Tx, url: &str) -> bool {
    record("openExternal", &[("url", url)]) || tx.open_url(url).is_ok()
}

/// Shows `path` in the file manager, or records it instead when recording is on. Every reveal in the
/// app goes through here, so none can skip the record; the browser engine links
/// `browser_policy::reveal_in_file_manager` itself, so the record cannot live there.
#[allow(clippy::disallowed_methods)]
pub fn reveal(path: &str) -> Result<browser_policy::VerifiedLocalPath, browser_policy::LocalPathError> {
    let verified = browser_policy::verify_local_path(path)?;
    if record("reveal", &[("path", &verified.path)]) {
        return Ok(verified);
    }
    browser_policy::reveal_in_file_manager(&verified.path)
}
