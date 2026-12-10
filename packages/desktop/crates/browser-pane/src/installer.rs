//! The engine's availability state, its failure messages, and, with the `engine` feature, where
//! installed engines live (`browser-engine\<version>\OpenCode Browser Engine`), which one runs,
//! and the socket the app talks to it on. `source` says where a new one comes from and which
//! ones this build accepts, `download` and `unpack` fetch and install it, `prefetch` runs the job.

#[cfg(feature = "engine")]
use std::path::{Path, PathBuf};

#[cfg(feature = "engine")]
use net_trust::sidecar::{
    any_reparse_or_symlink, discard_dir_to_trash, is_plain_file, is_storage_full, move_dir_to_trash,
    scan_dir_versions, sweep_dead_staging_dirs, sweep_stale_part_files,
};
use rune::time::Instant;
#[cfg(feature = "engine")]
use sha2::{Digest, Sha256};

pub use crate::ended::Ended;
#[cfg(feature = "engine")]
pub(crate) use net_trust::sidecar::{debug_env_os as dev_override, is_reparse_or_symlink};

/// The engine programs this build speaks to: an engine's version is CEF's (`156.0.26`) and this
/// revision (`156.0.26.1`). Bump it when the app needs an engine built from newer engine code (a
/// protocol change); a release of a newer CEF with the same revision is an update for every app
/// that accepts it.
pub const ENGINE_REVISION: u32 = 45;
pub const ENGINE_BUNDLE_NAME: &str = if cfg!(any(windows, target_os = "linux")) {
    "OpenCode Browser Engine"
} else {
    "OpenCode Browser Engine.app"
};
pub const ENGINE_BIN_REL: &str = if cfg!(windows) {
    "opencode-browser-engine.exe"
} else if cfg!(target_os = "linux") {
    "opencode-browser-engine"
} else {
    "Contents/MacOS/opencode-browser-engine"
};
/// Approximate archive size in decimal megabytes shown before the first download (macOS 128 MB,
/// Linux 131 MB, Windows 142 MB; the index gives the exact size once read).
pub const ENGINE_DOWNLOAD_MB: u64 = if cfg!(windows) { 142 } else if cfg!(target_os = "linux") { 131 } else { 128 };

/// The file in a version's folder naming the trust rule that installed it (`source::marker`).
#[cfg(feature = "engine")]
pub(crate) const TRUST_MARKER: &str = "trust";
/// The OS named no folder for the app's data (`Fault::Dirs`).
#[cfg(feature = "engine")]
pub(crate) const NO_DIRS: &str = "the OS has no folder for the browser's data";

/// What went wrong getting the engine or keeping it running: each one names its cause and what
/// the user can do, and the app words it from its catalog (`Display` is the English the logs and
/// the agent tools read).
#[derive(Clone, Debug, PartialEq)]
pub enum Fault {
    /// This build has no engine download for its platform, or its source lists none.
    NotPublished,
    /// The source's manifest serves an engine revision this build does not accept.
    Incompatible { expected: u32, served: Version },
    /// The download's server couldn't be reached.
    Unreachable { host: String, why: Net },
    /// The server, a proxy or a filter refused the download (HTTP 401, 403, 407, 451).
    Blocked { host: String, status: u16 },
    /// The server answered with another error (404: the address is dead; 5xx: it's failing).
    Server { host: String, status: u16 },
    /// Something answered in the source's place with a page that isn't its index (a network's
    /// sign-in page, a filter).
    Unexpected { host: String },
    /// The connection ended part-way: `have` of `total` bytes are kept, and Retry goes on from there.
    Interrupted { have: u64, total: u64 },
    /// The bytes aren't the archive the index names (its size or SHA-256 differ, or it doesn't
    /// unpack): they're deleted, and Retry downloads it again.
    Corrupt,
    /// The archive isn't one this build trusts.
    Untrusted(Distrust),
    /// Before the download: the rest of it and what it unpacks to don't fit.
    NoSpace { need: u64, free: u64 },
    /// A write found the disk full.
    DiskFull,
    /// Installing couldn't get the memory it needs (a computer out of commit): the bytes so far
    /// stay, and Retry goes on from there.
    NoMemory,
    /// Writing the engine's files failed for another reason, in the OS's words.
    Write(String),
    /// The engine's folders couldn't be found or made (`what` says which, in English).
    Dirs(&'static str),
    /// Another app on this computer downloads the engine into the same folder right now.
    Busy,
    /// The OS refused to start the engine, in its words.
    Launch(String),
    /// Windows or security software stopped the engine from starting (an antivirus quarantine,
    /// Smart App Control, a policy), in the OS's words.
    Prevented(String),
    /// The installed engine's files are missing or damaged (the loader's exit code): the version
    /// is removed, and Retry downloads it again.
    Damaged(u32),
    /// The engine ended before it was ready, with this exit code.
    Exited(Option<u32>),
    /// The engine stopped after it ran (it crashed or was ended): how it ended, once the OS has
    /// said, and the last lines it wrote to stderr.
    Stopped { ended: Option<Ended>, stderr: Option<String> },
    /// The engine ended because the computer had no memory left to give it.
    OutOfMemory,
    /// The engine runs but doesn't answer (Retry ends it and starts a new one).
    Hung,
}

/// Why a server couldn't be reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Net {
    /// Its name didn't resolve (offline, or DNS).
    NotFound,
    /// Nothing answered on its address.
    Refused,
    TimedOut,
    /// The secure connection failed (a proxy or security software that inspects TLS, a clock).
    Secure,
    /// The proxy failed.
    Proxy,
    Other,
}

/// Why an archive isn't trusted.
#[derive(Clone, Debug, PartialEq)]
pub enum Distrust {
    /// A program in it is signed by someone else.
    Signer { file: String, signer: String },
    /// A program in it has no valid signature.
    Unsigned { file: String },
    /// Where it came from or its hash isn't what this build accepts.
    Rule,
}

impl Fault {
    /// Whether Retry can help: a build with nothing published can't.
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::NotPublished)
    }

    /// `url`'s host, as a fault names it.
    #[cfg(feature = "engine")]
    pub(crate) fn host(url: &str) -> String {
        net_trust::sidecar::url_host(url)
    }
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mb = |b: &u64| b.div_ceil(1_000_000);
        match self {
            Self::NotPublished => write!(f, "this build has no browser engine download for its platform"),
            Self::Incompatible { expected, served } => write!(f, "no compatible browser engine is published (expected revision {expected}, manifest served {served})"),
            Self::Unreachable { host, why } => write!(f, "couldn't reach {host} ({why:?})"),
            Self::Blocked { host, status } | Self::Server { host, status } => write!(f, "{host} answered HTTP {status}"),
            Self::Unexpected { host } => write!(f, "{host} answered with a page that isn't the engine's index"),
            Self::Interrupted { have, total } => write!(f, "the download stopped at {} of {} MB", mb(have), mb(total)),
            Self::Corrupt => write!(f, "the download didn't match its size and SHA-256"),
            Self::Untrusted(Distrust::Signer { file, signer }) => write!(f, "{file} is signed by {signer}"),
            Self::Untrusted(Distrust::Unsigned { file }) => write!(f, "{file} has no valid signature"),
            Self::Untrusted(Distrust::Rule) => write!(f, "the archive isn't one this build trusts"),
            Self::NoSpace { need, free } => write!(f, "needs {} MB, {} MB free", mb(need), mb(free)),
            Self::DiskFull => write!(f, "the disk is full"),
            Self::NoMemory => write!(f, "not enough memory to install the engine"),
            Self::Write(why) => write!(f, "couldn't write the engine's files: {why}"),
            Self::Dirs(what) => write!(f, "{what}"),
            Self::Busy => write!(f, "another app is downloading the engine"),
            Self::Launch(why) => write!(f, "couldn't start the engine: {why}"),
            Self::Prevented(why) => write!(f, "the engine was prevented from starting: {why}"),
            Self::Damaged(code) => write!(f, "the installed engine is damaged (exit code {code:#010x})"),
            Self::Exited(Some(code)) => write!(f, "the engine ended while starting (exit code {code:#010x})"),
            Self::Exited(None) => write!(f, "the engine ended while starting"),
            Self::Stopped { ended, stderr } => {
                let ended = ended.map(|e| format!(" ({e})")).unwrap_or_default();
                write!(f, "the engine stopped unexpectedly{ended}{}", stderr.as_ref().map(|s| format!(": {s}")).unwrap_or_default())
            }
            Self::OutOfMemory => write!(f, "the engine ran out of memory"),
            Self::Hung => write!(f, "the engine isn't responding"),
        }
    }
}

/// The engine's availability, one state machine that the pane and Settings read:
///
/// ```text
/// NotInstalled ─► Downloading ─► Verifying ─► Installed ─► Connecting ─► Ready
///                  │   ▲    │                     ▲            │
///                  ▼   │    ▼                     └─ found on disk at launch
///             Paused(reason)  Failed(retry_at) ─► Downloading (at retry_at, or Retry)
///                                  ▲
///                                  └─ the engine process went away, or stopped answering
///                                     (Retry starts it again; a late answer takes it back)
/// ```
///
/// `Downloading` is the download a page waits for (full speed, one try). A launch that finds no
/// engine this build accepts downloads it quietly once the app is up (`BrowserHost::fetch_in_background`),
/// and an update downloads beside the running engine, once a run after its first page opens:
/// neither shows here, until a page opens and joins it. Nothing of this runs before the app has
/// drawn and takes input: no request, timer or thread.
#[derive(Clone, Debug, PartialEq)]
pub enum EngineStatus {
    /// This build has no engine for its platform (built without the `engine` feature, or without a
    /// Unix-socket engine), so the pane never downloads or starts one.
    Unsupported,
    /// Not looked for by this host yet: a page that opens (or BrowserHost::prepare) finds out.
    /// The launch's quiet fetch leaves it so: what it installs is found when a page looks.
    Unchecked,
    NotInstalled,
    Downloading { downloaded_bytes: u64, total_bytes: Option<u64> },
    /// The archive is in; its hash and signatures are checked and it moves into place.
    Verifying,
    /// The background download waits for the OS to allow it. Opening the pane goes ahead anyway.
    Paused(PauseReason),
    /// On disk, not running.
    Installed,
    Connecting,
    Ready,
    Failed(Failure),
}

/// Why a download or start failed, and when the background download tries again (`None`: waits for Retry).
#[derive(Clone, Debug, PartialEq)]
pub struct Failure {
    pub fault: Fault,
    pub retry_at: Option<Instant>,
}

impl EngineStatus {
    /// The engine runs but didn't answer a request in time.
    pub fn is_hung(&self) -> bool {
        matches!(self, Self::Failed(f) if f.fault == Fault::Hung)
    }

    /// The source publishes no engine or only an incompatible revision for this build.
    pub fn is_source_unavailable(&self) -> bool {
        matches!(self, Self::Failed(f) if matches!(f.fault, Fault::NotPublished | Fault::Incompatible { .. }))
    }
}

impl Failure {
    pub fn retrying(fault: Fault, at: Instant) -> Self {
        Self { fault, retry_at: Some(at) }
    }
}

impl From<Fault> for Failure {
    fn from(fault: Fault) -> Self {
        Self { fault, retry_at: None }
    }
}

impl std::fmt::Display for Failure {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.fault.fmt(f)
    }
}

/// Why the background download is paused, as the OS reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PauseReason {
    /// The connection is metered (or roaming, or over its data limit).
    Metered,
    /// The computer runs on its battery.
    OnBattery,
    /// The computer saves energy (Windows' battery saver, macOS's Low Power Mode).
    BatterySaver,
}

impl PauseReason {
    pub fn describe(self) -> &'static str {
        match self {
            Self::Metered => "Paused on a metered connection",
            Self::OnBattery => "Paused on battery power",
            Self::BatterySaver => "Paused while the computer saves energy",
        }
    }
}

/// An engine's version: CEF's three numbers, then the engine revision (`ENGINE_REVISION`).
/// Written `156.0.26.1` (its folder) or `156.0.26-1` (the index's release version).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct Version {
    pub cef: [u32; 3],
    pub revision: u32,
}

impl Version {
    pub fn parse(s: &str) -> Option<Self> {
        let mut parts = s.trim().split(['.', '-']).map(|p| p.parse::<u32>().ok());
        let v = Self { cef: [parts.next()??, parts.next()??, parts.next()??], revision: parts.next()?? };
        parts.next().is_none().then_some(v)
    }

    /// Whether this build speaks to an engine of this version.
    pub fn accepted(self) -> bool {
        self.revision == ENGINE_REVISION
    }
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let [a, b, c] = self.cef;
        write!(f, "{a}.{b}.{c}.{}", self.revision)
    }
}

/// Where everything of the engine lives, the third input beside the source and the trust rule:
/// its state folder holds installed versions and browser profiles, its cache folder the sockets.
#[cfg(feature = "engine")]
static HOME: std::sync::OnceLock<rune::dirs::AppDirs> = std::sync::OnceLock::new();

/// Sets the engine's folders, once, before any page opens.
#[cfg(feature = "engine")]
pub fn set_home(dirs: rune::dirs::AppDirs) {
    HOME.set(dirs).ok();
}

/// The app quits: an engine download that runs in the background stops where it is, its threads
/// get normal priority back for what they still do, and it closes the files it writes
/// ([`quit_wait`] waits for that).
pub fn quit() {
    #[cfg(feature = "engine")]
    crate::prefetch::Prefetch::global().quit();
}

/// The quit's last step, after [`quit`]: waits, half a second at most, until the engine's download
/// has closed the files it writes, so the process's end has none of them to close (Windows
/// Defender scans a half-written DLL inside that close, for seconds). False when still open.
pub fn quit_wait() -> bool {
    #[cfg(feature = "engine")]
    return crate::prefetch::Prefetch::global().wait_closed();
    #[cfg(not(feature = "engine"))]
    true
}

#[cfg(feature = "engine")]
pub(crate) fn engine_dirs() -> Option<rune::dirs::AppDirs> {
    HOME.get().cloned().or_else(|| rune::dirs::AppDirs::new("co.anomaly.opencode"))
}

#[cfg(feature = "engine")]
pub(crate) fn fallback_dir() -> PathBuf {
    #[cfg(unix)]
    return std::env::temp_dir().join(format!("co.anomaly.opencode-{}", user_id()));
    #[cfg(not(unix))]
    std::env::temp_dir().join("co.anomaly.opencode")
}

#[cfg(all(feature = "engine", unix))]
#[allow(unsafe_code)]
fn user_id() -> u32 {
    // SAFETY: geteuid takes no pointers and returns the effective uid of this process.
    unsafe { libc::geteuid() }
}

#[cfg(feature = "engine")]
pub fn try_engines_root() -> Option<PathBuf> {
    Some(engine_dirs()?.state().join("browser-engine"))
}

/// An installed engine: its version and its executable.
#[cfg(feature = "engine")]
#[derive(Clone, Debug)]
pub struct Installed {
    pub version: Option<Version>,
    pub bin: PathBuf,
}

/// The engine to start: `OPENCODE_BROWSER_ENGINE_BIN` or `OPENCODE_BROWSER_ENGINE_APP` in debug
/// builds, and otherwise the newest complete, trusted installed version this build accepts.
#[cfg(feature = "engine")]
pub fn installed() -> Option<Installed> {
    if let Some(bin) = dev_override("OPENCODE_BROWSER_ENGINE_BIN").map(PathBuf::from).filter(|p| p.is_file()) {
        return Some(Installed { version: None, bin });
    }
    if let Some(bin) = dev_override("OPENCODE_BROWSER_ENGINE_APP").map(|app| PathBuf::from(app).join(ENGINE_BIN_REL)).filter(|p| p.is_file()) {
        return Some(Installed { version: None, bin });
    }
    let root = try_engines_root()?;
    installed_versions(&root)
        .into_iter()
        .filter(|v| {
            let dir = root.join(v.to_string());
            v.accepted() && is_complete(&dir) && crate::source::accepts_install(&dir)
        })
        .max()
        .map(|version| Installed { version: Some(version), bin: bin_in(&root.join(version.to_string())) })
}

/// True when `version_dir` is a non-link directory holding every platform entry binary and
/// paired CEF runtime file required for a complete install.
#[cfg(feature = "engine")]
pub(crate) fn is_complete(version_dir: &Path) -> bool {
    let bundle = version_dir.join(ENGINE_BUNDLE_NAME);
    let bin = bin_in(version_dir);
    if any_reparse_or_symlink(&[version_dir, &bundle]) || !is_plain_file(&bin) {
        return false;
    }
    #[cfg(windows)]
    let extras = ["opencode-browser-engine.dll", "chrome_elf.dll", "libcef.dll"];
    #[cfg(target_os = "linux")]
    let extras = ["opencode-browser-engine-helper", "libcef.so"];
    #[cfg(target_os = "macos")]
    let extras = [
        "Contents/Frameworks/Chromium Embedded Framework.framework/Chromium Embedded Framework",
        "Contents/Frameworks/Chromium Embedded Framework.framework/Libraries/libcef_sandbox.dylib",
    ];
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    let extras: [&str; 0] = [];
    extras.iter().all(|name| {
        let file = if cfg!(target_os = "macos") { bundle.join(name) } else { bin.with_file_name(name) };
        is_plain_file(&file)
    })
}

/// The versions with a folder in `root`, accepted by this build or not.
#[cfg(feature = "engine")]
pub(crate) fn installed_versions(root: &Path) -> Vec<Version> {
    scan_dir_versions(root, Version::parse)
}

/// The executable inside a version's folder.
#[cfg(feature = "engine")]
pub(crate) fn bin_in(version_dir: &Path) -> PathBuf {
    version_dir.join(ENGINE_BUNDLE_NAME).join(ENGINE_BIN_REL)
}

/// Removes obsolete version folders (keeping `keep`, anything newer, and the newest of each other
/// revision; Linux keeps `keep` and the newest other version), dead unpacking folders, and unused
/// cached CEF runtimes. Moves folders aside before removing so running Windows engines stay intact.
#[cfg(feature = "engine")]
pub(crate) fn remove_old(root: &Path, keep: Version) {
    let versions = installed_versions(root);
    #[cfg(target_os = "linux")]
    let candidates: Vec<Version> = {
        let other = versions.iter().copied().filter(|&v| v != keep).max();
        versions.iter().copied().filter(|&v| v != keep && Some(v) != other).collect()
    };
    #[cfg(not(target_os = "linux"))]
    let candidates = net_trust::sidecar::removable_versions(&versions, keep, |v| v.revision);
    for v in candidates {
        let name = v.to_string();
        let dir = root.join(&name);
        if is_reparse_or_symlink(&dir) {
            continue;
        }
        #[cfg(target_os = "linux")]
        let _executables = {
            let bin = bin_in(&dir);
            // Linux denies write-open on a running ELF (ETXTBSY) and exec while held open.
            let open = |path| std::fs::OpenOptions::new().write(true).open(path);
            let Ok(main) = open(bin.clone()) else { continue };
            let Ok(helper) = open(bin.with_file_name("opencode-browser-engine-helper")) else { continue };
            (main, helper)
        };
        move_dir_to_trash(root, &dir, &name);
    }
    sweep_unpacking(root);
    let mut keep_cefs: Vec<[u32; 3]> = installed_versions(root).into_iter().map(|v| v.cef).collect();
    if !keep_cefs.contains(&keep.cef) {
        keep_cefs.push(keep.cef);
    }
    // Also protect CEF versions referenced by any in-flight staging directory or partial download.
    for v in scan_dir_versions(root, |name| {
        let n = name.strip_prefix('.')?;
        n.split_once(".staging-")
            .map(|(v, _)| v)
            .or_else(|| n.strip_suffix(".part")?.rsplit_once('-').map(|(v, _)| v))
            .and_then(Version::parse)
    }) {
        if !keep_cefs.contains(&v.cef) {
            keep_cefs.push(v.cef);
        }
    }
    crate::cef_runtime::remove_unused(root, keep.cef, &keep_cefs);
}

/// Removes dead unpacking and trash folders left behind by an exited process.
#[cfg(feature = "engine")]
pub(crate) fn sweep_unpacking(root: &Path) {
    sweep_dead_staging_dirs(root, |v| Version::parse(v).is_some(), crate::background::pid_alive);
}

/// Removes partial downloads untouched for 24 hours without disturbing locked active downloads.
#[cfg(feature = "engine")]
pub(crate) fn sweep_partials(root: &Path) {
    sweep_stale_part_files(root, std::time::Duration::from_secs(24 * 60 * 60), |v| Version::parse(v).is_some());
}

#[cfg(feature = "engine")]
pub fn try_socket_path() -> Result<PathBuf, &'static str> {
    if let Some(custom) = dev_override("OPENCODE_BROWSER_SOCKET") {
        return custom_socket(Path::new(&custom));
    }
    let dirs = engine_dirs().ok_or(NO_DIRS)?;
    let name = socket_name();
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::DirBuilderExt;
        // Dedicated private IPC dir; validate ownership and mode 0700 before use.
        let dir = dirs.cache().join("ipc");
        std::fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir).map_err(|_| "Couldn't create the browser socket directory.")?;
        let dir = dir.canonicalize().map_err(|_| "Couldn't resolve the browser socket directory.")?;
        custom_socket(&dir.join(name)).map_err(|_| "The browser IPC directory must be owned by you with mode 0700 and have secure parent directories.")
    }
    #[cfg(not(target_os = "linux"))]
    {
        create_private_dir(dirs.cache()).ok();
        fit_socket(dirs.cache().join(name))
    }
}

/// Longest path `sun_path` accepts (104 bytes on macOS, 108 on Windows, with NUL).
#[cfg(all(feature = "engine", not(target_os = "linux")))]
const SOCKET_PATH_MAX: usize = if cfg!(target_os = "macos") { 103 } else { 107 };
/// Length of `/s-<16 hex>.sock` appended under the short socket temp dir.
#[cfg(all(feature = "engine", not(target_os = "linux")))]
const SHORT_SOCKET_LEAF: usize = 24;

/// Returns `path` when it fits `sun_path`, else hashes it into a short private per-user temp dir.
#[cfg(all(feature = "engine", not(target_os = "linux")))]
fn fit_socket(path: PathBuf) -> Result<PathBuf, &'static str> {
    const ERR: &str = "Couldn't create the browser socket directory.";
    if path.as_os_str().len() <= SOCKET_PATH_MAX {
        return Ok(path);
    }
    let hash = hex_sha256_prefix(path.as_os_str().as_encoded_bytes(), 8);
    let tmp = std::env::temp_dir();
    let candidate = tmp.join("opencode-browser");
    let dir = if candidate.as_os_str().len() + SHORT_SOCKET_LEAF <= SOCKET_PATH_MAX {
        candidate
    } else {
        short_socket_dir(&tmp)
    };
    create_private_dir(&dir).map_err(|_| ERR)?;
    let short = dir.join(format!("s-{hash}.sock"));
    if short.as_os_str().len() > SOCKET_PATH_MAX {
        return Err(ERR);
    }
    Ok(short)
}

/// macOS fallback when `TMPDIR` is too long: system per-user temp dir via `confstr`.
#[cfg(all(feature = "engine", target_os = "macos"))]
#[allow(unsafe_code)]
fn short_socket_dir(tmp: &Path) -> PathBuf {
    use std::os::unix::ffi::OsStrExt;
    let mut buf = [0u8; 1024];
    // SAFETY: confstr writes at most `buf.len()` bytes (NUL included) and returns needed size (0 on failure).
    let n = unsafe { libc::confstr(libc::_CS_DARWIN_USER_TEMP_DIR, buf.as_mut_ptr().cast(), buf.len()) };
    let base = if n > 1 && n <= buf.len() { PathBuf::from(std::ffi::OsStr::from_bytes(&buf[..n - 1])) } else { tmp.to_path_buf() };
    base.join("opencode-browser")
}

/// Windows fallback when `%TEMP%` is too long: 8.3 short path, or a private short directory.
#[cfg(all(feature = "engine", windows))]
#[allow(unsafe_code)]
fn short_socket_dir(tmp: &Path) -> PathBuf {
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    let wide: Vec<u16> = tmp.as_os_str().encode_wide().chain(Some(0)).collect();
    let mut buf = [0u16; 1024];
    // SAFETY: `wide` is NUL-terminated; `GetShortPathNameW` writes at most `buf.len()` UTF-16 units.
    let n = unsafe { windows::Win32::Storage::FileSystem::GetShortPathNameW(windows::core::PCWSTR(wide.as_ptr()), Some(&mut buf)) } as usize;
    let base = if n > 0 && n < buf.len() { PathBuf::from(std::ffi::OsString::from_wide(&buf[..n])) } else { tmp.to_path_buf() };
    let short = base.join("opencode-browser");
    if short.as_os_str().len() + SHORT_SOCKET_LEAF <= SOCKET_PATH_MAX {
        return short;
    }
    // No 8.3 name either (8.3 off, ReFS, Dev Drive): a short folder only this user can open.
    crate::private_dir::private_short_dir().unwrap_or(short)
}

/// Validates a custom socket path (on Linux, requires an existing owned 0700 private directory).
#[cfg(feature = "engine")]
pub(crate) fn custom_socket(path: &Path) -> Result<PathBuf, &'static str> {
    #[cfg(target_os = "linux")]
    {
        use std::os::unix::fs::MetadataExt;
        const ERR: &str = "Choose an existing private directory (mode 0700, no symlinks) for the browser socket.";
        let path = std::path::absolute(path).map_err(|_| ERR)?;
        let parent = path.parent().ok_or(ERR)?;
        let uid = user_id();
        let mut prefix = PathBuf::new();
        for component in parent.components() {
            prefix.push(component);
            let meta = prefix.symlink_metadata().map_err(|_| ERR)?;
            if !meta.is_dir() || (meta.uid() != 0 && meta.uid() != uid) {
                return Err(ERR);
            }
            if prefix == parent {
                if meta.uid() != uid || meta.mode() & 0o7777 != 0o700 {
                    return Err(ERR);
                }
            } else if meta.mode() & 0o022 != 0 && meta.mode() & 0o1000 == 0 {
                // A sticky ancestor (e.g. /tmp) protects the next owned directory.
                return Err(ERR);
            }
        }
        path.file_name().ok_or(ERR)?;
        Ok(path)
    }
    #[cfg(not(target_os = "linux"))]
    Ok(path.to_owned())
}

/// Per-executable socket file name so each app installation runs its own sidecar.
#[cfg(feature = "engine")]
pub fn socket_name_for(exe: &Path, uid: u32) -> String {
    format!("browser-{uid}-{}.sock", exe_tag(exe))
}

#[cfg(feature = "engine")]
fn socket_name() -> String {
    #[cfg(unix)]
    let uid = user_id();
    #[cfg(windows)]
    let uid = 0;
    socket_name_for(&std::env::current_exe().unwrap_or_default(), uid)
}

#[cfg(feature = "engine")]
fn hex_sha256_prefix(bytes: &[u8], n: usize) -> String {
    Sha256::digest(bytes)[..n].iter().map(|b| format!("{b:02x}")).collect()
}

/// Eight hex digits of the executable path's hash, pairing an app's socket with its profile.
#[cfg(feature = "engine")]
pub(crate) fn exe_tag(exe: &Path) -> String {
    hex_sha256_prefix(exe.as_os_str().as_encoded_bytes(), 4)
}

#[cfg(all(feature = "engine", not(target_os = "linux")))]
fn create_private_dir(dir: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(dir)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

/// A failed write's fault: disk full or the OS's error message.
#[cfg(feature = "engine")]
pub(crate) fn err_write(err: &std::io::Error) -> Fault {
    if is_storage_full(err) { Fault::DiskFull } else { Fault::Write(err.to_string()) }
}

/// Removes a damaged or incomplete version safely without following symlinks or Windows junctions.
#[cfg(feature = "engine")]
pub(crate) fn discard(root: &Path, version: Version) {
    discard_dir_to_trash(root, &version.to_string());
}
