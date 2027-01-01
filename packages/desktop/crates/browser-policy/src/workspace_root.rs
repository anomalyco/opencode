//! Workspace root confinement checks shared by `oc-preview://` and local `file://` routing.
//!
//! - [`is_safe_workspace_root`] is strictly lexical so it works identically on local roots and
//!   cross-OS remote workspace roots (for example, a remote Linux `/remote/work` evaluated on
//!   Windows) without touching disk or network.
//! - [`is_safe_local_workspace_root`] is for callers about to touch a known-local root on this
//!   machine: it refuses UNC/device namespaces, verifies `root` fail-closed via
//!   [`local_fs::verify_local_path`] (refusing symlinked/junction local roots), and re-checks
//!   [`is_safe_workspace_root`] against the verified physical directory.

#[cfg(not(target_arch = "wasm32"))]
use crate::local_fs;
#[cfg(not(target_arch = "wasm32"))]
use crate::local_path::is_unc_or_device_path;

fn normalize_root_lex(root: &str) -> Option<String> {
    let trimmed = root.trim();
    if trimmed.is_empty() || trimmed.chars().any(char::is_control) {
        return None;
    }
    let norm_raw = trimmed.replace('\\', "/");
    // Reject Win32 device (`\\.\...`) and NT object (`\??\...`) namespaces.
    if norm_raw.starts_with("//./") || norm_raw.starts_with("/??/") {
        return None;
    }
    // Extended-length prefix `\\?\...` is accepted ONLY for local drive paths (`\\?\C:\...`);
    // `\\?\UNC\...`, `\\?\Volume{...}`, `\\?\GlobalRoot\...`, etc. are rejected.
    let stripped = if let Some(after_ext) = norm_raw.strip_prefix("//?/") {
        let ab = after_ext.as_bytes();
        if ab.len() < 3 || !ab[0].is_ascii_alphabetic() || ab[1] != b':' || ab[2] != b'/' {
            return None;
        }
        after_ext
    } else {
        norm_raw.as_str()
    };
    let stripped = if stripped.len() >= 3
        && stripped.as_bytes()[0] == b'/'
        && stripped.as_bytes()[1].is_ascii_alphabetic()
        && stripped.as_bytes()[2] == b':'
    {
        &stripped[1..]
    } else {
        stripped
    };
    // Reject leading `///...` (which Unix collapses to `/` and would evade UNC/prefix checks).
    if stripped.starts_with("///") {
        return None;
    }
    // Reject drive-relative roots (`C:Windows`) and non-absolute paths (`foo/bar`).
    let sb = stripped.as_bytes();
    let is_drive_abs = sb.len() >= 3 && sb[0].is_ascii_alphabetic() && sb[1] == b':' && sb[2] == b'/';
    let is_drive_bare = sb.len() == 2 && sb[0].is_ascii_alphabetic() && sb[1] == b':';
    let is_slash_abs = stripped.starts_with('/');
    if !(is_drive_abs || is_drive_bare || is_slash_abs) {
        return None;
    }
    let clean = if stripped == "/" { "/" } else { stripped.trim_end_matches('/') };
    if clean.is_empty() {
        return None;
    }
    // Reject internal `//` empty segments (after optional leading UNC `//`) so `C://Windows` or
    // `/etc//passwd` cannot bypass broad-root prefix matching on remote workspaces.
    let body = clean.strip_prefix("//").unwrap_or(clean);
    if body.is_empty() || body.contains("//") {
        return None;
    }
    // Reject any dot-traversal segment so non-existent remote roots like `/foo/..` cannot evade checks.
    if clean.split('/').any(|seg| seg == "." || seg == "..") {
        return None;
    }
    Some(if cfg!(windows) { clean.to_ascii_lowercase() } else { clean.to_owned() })
}

/// Classification of whether a workspace root is narrow enough for browser previews.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WorkspaceRootSafety {
    /// Narrow enough to confine isolated `oc-preview://` / `file://` previews.
    Safe,
    /// The user's home directory (`$HOME`).
    Home,
    /// Too broad (filesystem root, drive root, UNC root, OS system tree, `$HOME` ancestor, or
    /// broad top-level home folder such as `Desktop`, `Documents`, `Downloads`, `AppData`,
    /// `Library`).
    Broad,
    /// Empty, malformed, relative, device namespace, or traversal path.
    Invalid,
}

/// Result of resolving a local workspace root for browser previews, preserving why a broad root
/// was refused so callers can show an accurate explanation without weakening confinement.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LocalWorkspaceRoot {
    /// Verified physical directory safe for browser previews.
    Safe(String),
    /// Refused because the root (or its resolved physical path) is `$HOME`.
    Home,
    /// Refused because the root (or its resolved physical path) is too broad.
    Broad,
    /// Refused for another reason (missing, UNC/device path, unreadable, non-local volume).
    Unsafe,
}

/// Lexical classification of whether `root` is narrow enough to confine previews and `file://`
/// URLs (matching `#63002` `disk/preview-scope.ts:25-31`). Touches neither disk nor network.
pub fn classify_workspace_root(root: &str, home: Option<&str>) -> WorkspaceRootSafety {
    let Some(lex) = normalize_root_lex(root) else {
        return WorkspaceRootSafety::Invalid;
    };
    let home_lex = home.and_then(normalize_root_lex);
    let usr_home = home_lex.as_deref().filter(|h| is_usr_home_lex(h));
    if is_broad_root_lex(&lex)
        && !usr_home.is_some_and(|h| eq_path_lex(&lex, h) || is_strictly_within_lex(&lex, h))
    {
        return WorkspaceRootSafety::Broad;
    }
    if let Some(h) = home_lex.as_deref() {
        if eq_path_lex(&lex, h) {
            return WorkspaceRootSafety::Home;
        }
        if is_home_broad_lex(&lex, h) {
            return WorkspaceRootSafety::Broad;
        }
    }
    // Treat `/root` like a home directory even when `home` is `None` (cross-OS remote Linux
    // sessions): block bare `/root` and its broad top-level folders, while allowing `/root/<project>`.
    if eq_path_lex(&lex, "/root") {
        return WorkspaceRootSafety::Home;
    }
    if is_home_broad_lex(&lex, "/root") {
        return WorkspaceRootSafety::Broad;
    }
    WorkspaceRootSafety::Safe
}

/// Lexical check of whether `root` is a narrow enough workspace directory to confine previews
/// and `file://` URLs (matching `#63002` `disk/preview-scope.ts:25-31`).
///
/// Valid for both local and cross-OS remote workspace paths (e.g. a remote Linux `/remote/work`
/// root evaluated on Windows); touches neither disk nor network. Refuses filesystem roots (`/`),
/// Windows drive roots (`C:\`), UNC/device namespaces, OS system trees, broad container roots,
/// and (when `home` is provided) the user's home directory and its top-level system directories
/// (`Desktop`, `Documents`, `Downloads`, `AppData`, `AppData/Local`, `AppData/Roaming`, `Library`).
pub fn is_safe_workspace_root(root: &str, home: Option<&str>) -> bool {
    classify_workspace_root(root, home) == WorkspaceRootSafety::Safe
}

/// Purely lexical containment check used ONLY for refusal copy (never for granting file access):
/// returns whether decoded absolute path `target` lies inside `root` (including `/` and drive roots).
pub fn path_within_root_lex(target: &str, root: &str) -> bool {
    let Some(root_lex) = normalize_root_lex(root) else {
        return false;
    };
    let Some(target_lex) = normalize_root_lex(target) else {
        return false;
    };
    if root_lex == "/" {
        return target_lex.starts_with('/') && target_lex.len() > 1;
    }
    is_strictly_within_lex(&target_lex, &root_lex)
}

/// Resolves and caches the local machine's `$HOME` directory once per process (per distinct raw
/// input string), avoiding repeated `home` filesystem walks when checking workspace roots while
/// never touching UNC, mapped/`subst`-to-UNC, or autofs paths.
pub fn resolve_local_home(raw_home: &str) -> Option<String> {
    #[cfg(target_arch = "wasm32")]
    {
        normalize_root_lex(raw_home)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        static HOME_CACHE: std::sync::OnceLock<std::sync::Mutex<Option<(String, Option<String>)>>> =
            std::sync::OnceLock::new();
        let lock = HOME_CACHE.get_or_init(|| std::sync::Mutex::new(None));
        if let Ok(guard) = lock.lock()
            && let Some((cached_raw, cached_val)) = guard.as_ref()
            && cached_raw == raw_home
        {
            return cached_val.clone();
        }
        let resolved = local_fs::resolve_local_root(raw_home).ok().map(|v| v.path);
        if let Ok(mut guard) = lock.lock() {
            *guard = Some((raw_home.to_owned(), resolved.clone()));
        }
        resolved
    }
}

/// Resolves a known-local workspace root directory ONCE on first use, permitting a local symlink
/// or junction alias to another verified local fixed-drive / `MNT_LOCAL` directory (never touching
/// SMB/autofs), applying the broad/system/home/home-ancestor check to BOTH the raw path and the
/// kernel-canonical physical path (case-insensitively on Windows and macOS, including against
/// cached canonical `home`), and returning the **resolved physical root**.
///
/// Callers MUST store and pass the returned physical root — NEVER the raw alias — into every
/// later check (`file_roots`, `safe_roots`, `verify_within_root`, `verify_local_path`), so
/// re-pointing the alias after pinning cannot move the workspace.
fn refusal_from_safety(safety: WorkspaceRootSafety) -> Option<LocalWorkspaceRoot> {
    match safety {
        WorkspaceRootSafety::Safe => None,
        WorkspaceRootSafety::Home => Some(LocalWorkspaceRoot::Home),
        WorkspaceRootSafety::Broad => Some(LocalWorkspaceRoot::Broad),
        WorkspaceRootSafety::Invalid => Some(LocalWorkspaceRoot::Unsafe),
    }
}

/// Resolves a known-local workspace root directory and preserves whether a refusal was caused by
/// `$HOME` or another broad directory (filesystem/system/top-level home root).
pub fn resolve_local_workspace_root_status(root: &str, home: Option<&str>) -> LocalWorkspaceRoot {
    if let Some(refused) = refusal_from_safety(classify_workspace_root(root, home)) {
        return refused;
    }
    #[cfg(target_arch = "wasm32")]
    {
        normalize_root_lex(root).map_or(LocalWorkspaceRoot::Unsafe, LocalWorkspaceRoot::Safe)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_unc_or_device_path(root) {
            return LocalWorkspaceRoot::Unsafe;
        }
        match local_fs::resolve_local_root(root) {
            Ok(verified) => {
                if let Some(refused) = refusal_from_safety(classify_workspace_root(&verified.path, home)) {
                    return refused;
                }
                if let Some(h_raw) = home {
                    // Fail closed if `$HOME` cannot be canonicalized (never grant a `/usr/` home
                    // exemption against an unverified raw path).
                    let canon_home = resolve_local_home(h_raw);
                    if let Some(refused) =
                        refusal_from_safety(classify_workspace_root(&verified.path, canon_home.as_deref()))
                    {
                        return refused;
                    }
                }
                LocalWorkspaceRoot::Safe(verified.path)
            }
            Err(_) => LocalWorkspaceRoot::Unsafe,
        }
    }
}

/// Resolves a local workspace root for an uncached Play-click media request, validating every
/// directory component (including local root symlink aliases and `$HOME`) through pre-probe mount
/// protection BEFORE `openat` while enforcing the same broad/`$HOME` confinement as
/// [`resolve_local_workspace_root_status`].
pub fn resolve_local_media_workspace_root(root: &str, home: Option<&str>) -> Option<String> {
    if !is_safe_workspace_root(root, home) {
        return None;
    }
    #[cfg(target_arch = "wasm32")]
    {
        normalize_root_lex(root)
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_unc_or_device_path(root) {
            return None;
        }
        let verified = local_fs::resolve_local_media_root(root).ok()?;
        if !is_safe_workspace_root(&verified.path, home) {
            return None;
        }
        if let Some(h_raw) = home {
            let canon_home = local_fs::resolve_local_media_root(h_raw).ok().map(|v| v.path);
            if !is_safe_workspace_root(&verified.path, canon_home.as_deref()) {
                return None;
            }
        }
        Some(verified.path)
    }
}

/// Local-machine workspace root check for callers validating an already-physical root (fail-closed
/// on symlinks/junctions so `path_within_root` and the browser engine never re-resolve aliases).
pub fn is_safe_local_workspace_root(root: &str, home: Option<&str>) -> bool {
    if !is_safe_workspace_root(root, home) {
        return false;
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        if is_unc_or_device_path(root) {
            return false;
        }
        match local_fs::verify_local_path(root) {
            Ok(verified) => {
                if !is_safe_workspace_root(&verified.path, home) {
                    return false;
                }
                if let Some(h_raw) = home {
                    let canon_home = resolve_local_home(h_raw);
                    if !is_safe_workspace_root(&verified.path, canon_home.as_deref()) {
                        return false;
                    }
                }
            }
            Err(local_fs::LocalPathError::NotFound) => {
                if !local_fs::is_local_fixed_drive(root) {
                    return false;
                }
                if let Some(h_raw) = home {
                    let canon_home = resolve_local_home(h_raw);
                    if !is_safe_workspace_root(root, canon_home.as_deref()) {
                        return false;
                    }
                }
            }
            Err(_) => return false,
        }
    }
    true
}

fn is_broad_root_lex(lex: &str) -> bool {
    let lower = lex.to_ascii_lowercase();
    if lower == "/" {
        return true;
    }
    if lower.len() == 2 && lower.as_bytes()[0].is_ascii_alphabetic() && lower.as_bytes()[1] == b':' {
        return true;
    }
    if let Some(rest) = lower.strip_prefix("//") {
        // UNC server (`//server`) or share root (`//server/share`).
        return rest.split('/').filter(|s| !s.is_empty()).count() <= 2;
    }
    // Exact broad container roots (users parent dirs, `/var/home` on ostree/Silverblue, `/var`, `/private/var`).
    if matches!(lower.as_str(), "/users" | "/home" | "/var/home" | "/var" | "/private/var") {
        return true;
    }
    // Windows broad / OS system roots (`C:/Users`, `C:/Windows`, `C:/Program Files*`, `C:/ProgramData`).
    if lower.len() >= 3 && lower.as_bytes()[0].is_ascii_alphabetic() && lower.as_bytes()[1] == b':' && lower.as_bytes()[2] == b'/' {
        let tail = &lower[2..];
        if tail == "/users" {
            return true;
        }
        const WIN_SYSTEM_TREES: &[&str] = &[
            "/windows",
            "/program files",
            "/program files (x86)",
            "/programdata",
            "/system volume information",
        ];
        if WIN_SYSTEM_TREES.iter().any(|sys| tail == *sys || tail.starts_with(&format!("{sys}/"))) {
            return true;
        }
    }
    // Unix / macOS OS system trees (exact or subtree).
    const UNIX_SYSTEM_TREES: &[&str] = &[
        "/etc",
        "/private/etc",
        "/system",
        "/library",
        "/usr",
        "/bin",
        "/sbin",
        "/dev",
        "/proc",
        "/sys",
        "/boot",
    ];
    UNIX_SYSTEM_TREES.iter().any(|sys| lower == *sys || lower.starts_with(&format!("{sys}/")))
}

/// Whether normalized `home_lex` is a user home directory beneath `/usr/` (for example
/// `/usr/home/<user>` or `/usr/local/home/<user>`), excluding `/usr`, `/usr/local`, container
/// roots ending in `home`/`users`, and standard OS system subtrees such as `/usr/bin`, `/usr/lib`,
/// and `/usr/local/bin`.
fn is_usr_home_lex(home_lex: &str) -> bool {
    const USR_SYSTEM_DIRS: &[&str] = &[
        "bin",
        "sbin",
        "lib",
        "lib32",
        "lib64",
        "libx32",
        "libexec",
        "include",
        "share",
        "src",
        "etc",
        "games",
        "man",
        "doc",
        "var",
        "opt",
        "standalone",
        "x11",
        "x11r6",
        "cellar",
        "homebrew",
    ];
    let lower = home_lex.to_ascii_lowercase();
    let Some(rest) = lower.strip_prefix("/usr/") else {
        return false;
    };
    let mut parts = rest.split('/');
    let Some(first) = parts.next() else {
        return false;
    };
    if USR_SYSTEM_DIRS.contains(&first) {
        return false;
    }
    let Some(second) = parts.next() else {
        return false;
    };
    let last = if first == "local" {
        if USR_SYSTEM_DIRS.contains(&second) {
            return false;
        }
        let Some(third) = parts.next() else {
            return false;
        };
        parts.last().unwrap_or(third)
    } else {
        parts.last().unwrap_or(second)
    };
    !matches!(last, "home" | "users")
}

fn is_strictly_within_lex(target_lex: &str, root_lex: &str) -> bool {
    target_lex.len() > root_lex.len()
        && target_lex.as_bytes()[root_lex.len()] == b'/'
        && eq_path_lex(&target_lex[..root_lex.len()], root_lex)
}

fn eq_path_lex(a: &str, b: &str) -> bool {
    if cfg!(any(windows, target_os = "macos")) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

fn is_home_broad_lex(lex: &str, home_lex: &str) -> bool {
    // Reject any proper ancestor of `home_lex` (e.g. `/var/home`, `/export/home`, `D:/Profiles`)
    // so a workspace root or resolved alias above `$HOME` cannot expose the entire home directory.
    if home_lex.len() > lex.len()
        && home_lex.as_bytes()[lex.len()] == b'/'
        && if cfg!(any(windows, target_os = "macos")) {
            home_lex.as_bytes()[..lex.len()].eq_ignore_ascii_case(lex.as_bytes())
        } else {
            home_lex.as_bytes()[..lex.len()] == *lex.as_bytes()
        }
    {
        return true;
    }
    const SYSTEM_SUFFIXES: &[&str] = &[
        "",
        "/Desktop",
        "/Documents",
        "/Downloads",
        "/AppData",
        "/AppData/Local",
        "/AppData/Roaming",
        "/Library",
    ];
    SYSTEM_SUFFIXES.iter().any(|suffix| {
        let candidate = if suffix.is_empty() {
            home_lex.to_owned()
        } else {
            format!("{home_lex}{suffix}")
        };
        if cfg!(any(windows, target_os = "macos")) {
            lex.eq_ignore_ascii_case(&candidate)
        } else {
            lex == candidate
        }
    })
}

#[cfg(not(target_arch = "wasm32"))]
pub(crate) fn path_within_root(target_lex: &str, root: &str, home: Option<&str>) -> bool {
    is_safe_local_workspace_root(root, home) && local_fs::verify_within_root(target_lex, root, false).is_some()
}
