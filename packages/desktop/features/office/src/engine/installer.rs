//! Where installed office engines live (`co.anomaly.opencode/office-engine/<version>/`),
//! version compatibility (`OFFICE_ENGINE_REVISION`), and failure types.
//! Mirrors `crates/browser-pane/src/installer.rs`.

#[cfg(not(target_arch = "wasm32"))]
use std::path::{Path, PathBuf};
#[cfg(not(target_arch = "wasm32"))]
use std::sync::OnceLock;
#[cfg(not(target_arch = "wasm32"))]
use std::sync::atomic::{AtomicU64, Ordering};

/// The office engine revision this build speaks to. An engine's version is BetterOffice's semver
/// (`0.5.1`) and this revision (`0.5.1.1` on disk, `0.5.1-1` in the release index). Bump it when
/// the desktop requires a newer `apps/office-engine` protocol or behavior; desktop updates with the
/// same revision reuse the already-installed engine without redownloading.
pub const OFFICE_ENGINE_REVISION: u32 = 6;

#[cfg(target_os = "macos")]
pub const ENGINE_BUNDLE_NAME: &str = "OpenCode Office Engine.app";
#[cfg(target_os = "macos")]
pub const ENGINE_BIN_REL: &str = "Contents/MacOS/opencode-office-engine";

#[cfg(not(target_os = "macos"))]
pub const ENGINE_BUNDLE_NAME: &str = "OpenCode Office Engine";
#[cfg(windows)]
pub const ENGINE_BIN_REL: &str = "opencode-office-engine.exe";
#[cfg(all(not(windows), not(target_os = "macos")))]
pub const ENGINE_BIN_REL: &str = "opencode-office-engine";

#[cfg(not(target_arch = "wasm32"))]
pub(crate) const TRUST_MARKER: &str = "trust";
#[cfg(not(target_arch = "wasm32"))]
pub(crate) const NO_DIRS: &str = "the OS has no folder for the office engine's data";

#[cfg(not(target_arch = "wasm32"))]
static HOME: OnceLock<rune::dirs::AppDirs> = OnceLock::new();
#[cfg(not(target_arch = "wasm32"))]
static DISCARD_SEQ: AtomicU64 = AtomicU64::new(0);

/// Sets the engine's home directories once at app startup (matching `browser-pane::installer::set_home`).
#[cfg(not(target_arch = "wasm32"))]
pub fn set_home(dirs: rune::dirs::AppDirs) {
    HOME.set(dirs).ok();
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn engine_dirs() -> Option<rune::dirs::AppDirs> {
    HOME.get().cloned().or_else(|| rune::dirs::AppDirs::new("co.anomaly.opencode"))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn try_engines_root() -> Option<PathBuf> {
    Some(engine_dirs()?.state().join("office-engine"))
}

#[cfg(not(target_arch = "wasm32"))]
#[allow(clippy::disallowed_methods)]
pub(crate) fn dev_override(name: &str) -> Option<std::ffi::OsString> {
    cfg!(debug_assertions)
        .then(|| std::env::var_os(name))
        .flatten()
        .filter(|v| !v.is_empty())
}

/// An engine version: BetterOffice's three numbers plus `OFFICE_ENGINE_REVISION`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub betteroffice: [u32; 3],
    pub revision: u32,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.trim().split(['.', '-']).map(|p| p.parse::<u32>().ok());
        let v = Self {
            betteroffice: [parts.next()??, parts.next()??, parts.next()??],
            revision: parts.next()??,
        };
        parts.next().is_none().then_some(v)
    }

    pub fn accepted(self) -> bool {
        self.revision == OFFICE_ENGINE_REVISION
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.betteroffice;
        write!(f, "{a}.{b}.{c}.{}", self.revision)
    }
}

/// Why a server couldn't be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Net {
    NotFound,
    Refused,
    TimedOut,
    Secure,
    Proxy,
    Other,
}

/// Why an archive isn't trusted.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Distrust {
    Signer { file: String, signer: String },
    Unsigned { file: String },
    Rule,
}

/// What went wrong getting or running the office engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Fault {
    NotPublished,
    Incompatible { expected: u32, served: Version },
    Unreachable { host: String, why: Net },
    Blocked { host: String, status: u16 },
    Server { host: String, status: u16 },
    Unexpected { host: String },
    Interrupted { have: u64, total: u64 },
    Corrupt,
    Untrusted(Distrust),
    DiskFull,
    NoMemory,
    Busy,
    Write(String),
    Dirs(&'static str),
    Launch(String),
    ProtocolMismatch { expected: u32, got: u32 },
    Stopped { stderr: Option<String> },
}

impl Fault {
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::NotPublished)
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub(crate) fn host(url: &str) -> String {
        let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
        rest.split(['/', '?', '#']).next().unwrap_or_default().to_owned()
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |b: &u64| b.div_ceil(1_000_000);
        match self {
            Self::NotPublished => write!(f, "This build has no Office viewer engine download for its platform."),
            Self::Incompatible { expected, served } => write!(
                f,
                "No compatible Office viewer engine is available for this build (needs revision {expected}, manifest serves {served}). Update OpenCode to use the Office viewer."
            ),
            Self::Unreachable { host, why } => write!(f, "Couldn't reach {host} ({why:?}). Check your connection and try again."),
            Self::Blocked { host, status } | Self::Server { host, status } => write!(f, "{host} answered HTTP {status}."),
            Self::Unexpected { host } => write!(f, "{host} answered with a page that isn't the Office engine index."),
            Self::Interrupted { have, total } => write!(f, "Download stopped at {} of {} MB.", mb(have), mb(total)),
            Self::Corrupt => write!(f, "The downloaded Office engine didn't match its expected size and SHA-256."),
            Self::Untrusted(Distrust::Signer { file, signer }) => write!(f, "{file} is signed by unexpected publisher {signer}."),
            Self::Untrusted(Distrust::Unsigned { file }) => write!(f, "{file} has no valid code signature."),
            Self::Untrusted(Distrust::Rule) => write!(f, "The Office engine archive isn't trusted by this build."),
            Self::DiskFull => write!(f, "The disk is full."),
            Self::NoMemory => write!(f, "Not enough memory to install the Office viewer engine."),
            Self::Busy => write!(f, "Another OpenCode window is installing the Office viewer engine. Try again in a moment."),
            Self::Write(why) => write!(f, "Couldn't write the Office engine files: {why}"),
            Self::Dirs(what) => write!(f, "{what}"),
            Self::Launch(why) => write!(f, "Couldn't start the Office engine: {why}"),
            Self::ProtocolMismatch { expected, got } => write!(f, "Office engine protocol mismatch (expected v{expected}, got v{got})."),
            Self::Stopped { stderr } => match stderr {
                Some(s) if !s.is_empty() => write!(f, "The Office engine stopped unexpectedly: {s}"),
                _ => write!(f, "The Office engine stopped unexpectedly."),
            },
        }
    }
}

/// An installed office engine on disk.
#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone, Debug)]
pub struct Installed {
    pub version: Option<Version>,
    pub bin: PathBuf,
}

/// Finds the office engine to start: debug `OPENCODE_OFFICE_ENGINE_BIN` override first, then
/// the newest complete trusted version in `<state>/office-engine/` matching `OFFICE_ENGINE_REVISION`.
#[cfg(not(target_arch = "wasm32"))]
pub fn installed() -> Option<Installed> {
    if let Some(bin) = dev_override("OPENCODE_OFFICE_ENGINE_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(Installed { version: None, bin });
    }
    let root = try_engines_root()?;
    installed_versions(&root)
        .into_iter()
        .filter(|v| {
            let dir = root.join(v.to_string());
            v.accepted() && is_complete(&dir) && super::source::accepts_install(&dir)
        })
        .max()
        .map(|version| Installed { version: Some(version), bin: bin_in(&root.join(version.to_string())) })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_complete(version_dir: &Path) -> bool {
    if is_reparse_or_symlink(version_dir) || is_reparse_or_symlink(&version_dir.join(ENGINE_BUNDLE_NAME)) {
        return false;
    }
    let bin = bin_in(version_dir);
    !is_reparse_or_symlink(&bin) && bin.is_file()
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn bin_in(version_dir: &Path) -> PathBuf {
    version_dir.join(ENGINE_BUNDLE_NAME).join(ENGINE_BIN_REL)
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn installed_versions(root: &Path) -> Vec<Version> {
    let Ok(entries) = std::fs::read_dir(root) else { return Vec::new() };
    entries.flatten().filter_map(|e| e.file_name().to_str().and_then(Version::parse)).collect()
}

/// Called only while holding the inter-process install lock (`unpack::install`).
#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn remove_old(root: &Path, keep: Version) {
    let versions = installed_versions(root);
    let newest_of = |revision: u32| versions.iter().filter(|v| v.revision == revision).max().copied();
    for v in &versions {
        if *v == keep || (v.revision != keep.revision && newest_of(v.revision) == Some(*v)) || *v > keep {
            continue;
        }
        let dir = root.join(v.to_string());
        if is_reparse_or_symlink(&dir) {
            continue;
        }
        let seq = DISCARD_SEQ.fetch_add(1, Ordering::Relaxed);
        let trash = root.join(format!(".{v}.old-{}-{seq}", std::process::id()));
        if std::fs::rename(&dir, &trash).is_ok() {
            std::fs::remove_dir_all(&trash).ok();
        }
    }
    sweep_staging(root);
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn sweep_staging(root: &Path) {
    let Ok(entries) = std::fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else { continue };
        let is_dir = name.starts_with('.') && (name.contains(".staging-") || name.contains(".old-"));
        let is_part = name.starts_with('.') && name.ends_with(".part");
        if !is_dir && !is_part {
            continue;
        }
        let path = entry.path();
        if !is_reparse_or_symlink(&path) {
            if is_part {
                std::fs::remove_file(path).ok();
            } else {
                std::fs::remove_dir_all(path).ok();
            }
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn err_write(err: &std::io::Error) -> Fault {
    #[cfg(windows)]
    let full = matches!(err.raw_os_error(), Some(39 | 112));
    #[cfg(unix)]
    let full = matches!(err.raw_os_error(), Some(libc::ENOSPC | libc::EDQUOT));
    #[cfg(not(any(windows, unix)))]
    let full = false;
    if full || err.kind() == std::io::ErrorKind::StorageFull {
        Fault::DiskFull
    } else {
        Fault::Write(err.to_string())
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn is_reparse_or_symlink(path: &Path) -> bool {
    let Ok(meta) = std::fs::symlink_metadata(path) else { return false };
    if meta.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    false
}
