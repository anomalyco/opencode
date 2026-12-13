//! Linux install detection (writable/read-only AppImage, single- and multi-arch `.deb`, `.rpm`)
//! and NixOS/Guix-compatible trusted binary lookup (`rpm`, `xdg-open`, `gio open`).

use std::fs;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{appimage, dirfd, unpacked};
use crate::engine::Engine;
use crate::feed;

/// Compile-time Linux packaging channel, matching `apps/desktop/scripts/package-linux.sh`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LinuxChannel {
    Stable,
    Dev,
    Beta,
    Local,
}

pub(super) const LINUX_CHANNEL: LinuxChannel = match option_env!("OPENCODE_RUNE_BUILD_CHANNEL") {
    Some(ch) => match ch.as_bytes() {
        b"stable" => LinuxChannel::Stable,
        b"dev" => LinuxChannel::Dev,
        b"beta" => LinuxChannel::Beta,
        _ => LinuxChannel::Local,
    },
    None => LinuxChannel::Local,
};

/// What the `.deb`, `.rpm`, and unpacked user install name themselves (`apps/desktop/scripts/package-linux.sh`).
pub(super) const PACKAGE: &str = match LINUX_CHANNEL {
    LinuxChannel::Stable => "opencode",
    LinuxChannel::Dev => "opencode-dev",
    LinuxChannel::Beta => "opencode-rune",
    LinuxChannel::Local => "opencode-dev-local",
};
const PACKAGED_EXE: &str = match LINUX_CHANNEL {
    LinuxChannel::Stable => "/usr/bin/opencode",
    LinuxChannel::Dev => "/usr/bin/opencode-dev",
    LinuxChannel::Beta => "/usr/bin/opencode-rune",
    LinuxChannel::Local => "/usr/bin/opencode-dev-local",
};
/// Channel ownership tag persisted in `install.json` so local and channel installs never overwrite each other.
pub(super) const RECEIPT_CHANNEL: &str = match LINUX_CHANNEL {
    LinuxChannel::Stable => "stable",
    LinuxChannel::Dev => "dev",
    LinuxChannel::Beta => "beta",
    LinuxChannel::Local => "local",
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum InstallKind {
    /// Writable unpacked user install (`<root>/bin/<slug>` + `<root>/install.json`): supports
    /// zero-temp `ocpatch-v1` CoW delta / `.tar.zst` staging, atomic directory `RENAME_EXCHANGE`,
    /// overlapped `'M'`/`'G'`/`'R'` handoff, and install-on-quit.
    UnpackedInPlace { root: PathBuf, parent_id: (u64, u64) },
    /// Writable regular AppImage at `$APPIMAGE`: supports full in-app stage, swap, and relaunch.
    /// Stores the verified parent directory `(dev, ino)` recorded at launch.
    AppImageInPlace { path: PathBuf, parent_id: (u64, u64) },
    /// Non-writable or symlinked AppImage: offers the direct HTTPS AppImage download link.
    AppImageExternal,
    Deb,
    Rpm,
}

impl InstallKind {
    pub fn suffix(&self) -> &'static str {
        match self {
            InstallKind::UnpackedInPlace { .. } => "zst",
            InstallKind::AppImageInPlace { .. } | InstallKind::AppImageExternal => "appimage",
            InstallKind::Deb => "deb",
            InstallKind::Rpm => "rpm",
        }
    }

    pub fn label(&self) -> &'static str {
        match self {
            InstallKind::UnpackedInPlace { .. } => "Unpacked (in-place)",
            InstallKind::AppImageInPlace { .. } => "AppImage (in-place)",
            InstallKind::AppImageExternal => "AppImage (download link)",
            InstallKind::Deb => "Deb (download link)",
            InstallKind::Rpm => "Rpm (download link)",
        }
    }
}

/// Resolves a system utility (`rpm`, `xdg-open`, `gio`) across standard FHS, NixOS/Guix system
/// profiles, and non-world-writable absolute `PATH` entries.
pub fn resolve_trusted_binary(name: &str) -> Option<PathBuf> {
    let uid = dirfd::effective_uid();
    let trusted_dir_ok = |dir: &Path| -> bool {
        dir.is_absolute()
            && fs::metadata(dir)
                .is_ok_and(|m| m.is_dir() && (m.mode() & 0o002 == 0) && (m.uid() == 0 || m.uid() == uid))
    };
    let candidate_ok = |path: &Path| -> bool {
        fs::metadata(path)
            .is_ok_and(|m| m.is_file() && (m.mode() & 0o111 != 0) && (m.mode() & 0o002 == 0))
    };
    for dir in [
        "/usr/bin",
        "/bin",
        "/run/current-system/sw/bin",
        "/run/current-system/profile/bin",
    ] {
        let cand = Path::new(dir).join(name);
        if candidate_ok(&cand) {
            return Some(cand);
        }
    }
    if let Some(path_env) = std::env::var_os("PATH") {
        for dir in std::env::split_paths(&path_env) {
            if !trusted_dir_ok(&dir) {
                continue;
            }
            let cand = dir.join(name);
            if candidate_ok(&cand) {
                return Some(cand);
            }
        }
    }
    None
}

fn dpkg_arch() -> &'static str {
    if cfg!(target_arch = "x86_64") {
        "amd64"
    } else if cfg!(target_arch = "aarch64") {
        "arm64"
    } else {
        std::env::consts::ARCH
    }
}

/// Detects whether `exe` is a writable AppImage, read-only AppImage, `.deb` (single or multi-arch),
/// `.rpm`, or an unsupported/externally-managed install (`None`).
pub fn detect_install(exe: &Path) -> Option<InstallKind> {
    if let Some(raw) = feed::env("APPIMAGE") {
        let path = PathBuf::from(&raw);
        if !path.is_absolute() || raw.contains('\0') || !path.is_file() {
            eprintln!("updater: ignoring invalid APPIMAGE path: {raw:?}");
            return None;
        }
        return match appimage::check_writable(&path) {
            Ok(parent_id) => Some(InstallKind::AppImageInPlace { path, parent_id }),
            Err(why) => {
                eprintln!(
                    "updater: AppImage at {} is not writable ({why}); using download link",
                    path.display()
                );
                Some(InstallKind::AppImageExternal)
            }
        };
    }
    if let Some((root, parent_id)) = unpacked::detect_unpacked(exe) {
        return Some(InstallKind::UnpackedInPlace { root, parent_id });
    }
    let canonical = exe.canonicalize().ok();
    let is_packaged =
        exe == Path::new(PACKAGED_EXE) || canonical.as_deref() == Some(Path::new(PACKAGED_EXE));
    if !is_packaged {
        return None;
    }
    let arch = dpkg_arch();
    if Path::new(&format!("/var/lib/dpkg/info/{PACKAGE}.list")).is_file()
        || Path::new(&format!("/var/lib/dpkg/info/{PACKAGE}:{arch}.list")).is_file()
    {
        return Some(InstallKind::Deb);
    }
    if let Some(rpm_bin) = resolve_trusted_binary("rpm") {
        let rpm = Command::new(rpm_bin)
            .args(["-q", "--quiet", PACKAGE])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        if rpm.is_ok_and(|s| s.success()) {
            return Some(InstallKind::Rpm);
        }
    }
    None
}

/// Opens an external download URL through `Engine::preflight_external_url` (`harness_log`) using
/// `xdg-open` with a `gio open` fallback.
pub fn open_external_url(url: &str) -> Result<(), String> {
    let Some(trimmed) = Engine::preflight_external_url(url)? else {
        return Ok(());
    };
    if let Some(opener) = resolve_trusted_binary("xdg-open") {
        let status = Command::new(opener)
            .arg(trimmed)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status {
            Ok(s) if s.success() => return Ok(()),
            Ok(s) => eprintln!("updater: xdg-open exited with {s}; trying gio open"),
            Err(e) => eprintln!("updater: xdg-open failed ({e}); trying gio open"),
        }
    }
    if let Some(gio) = resolve_trusted_binary("gio") {
        let status = Command::new(gio)
            .args(["open", trimmed])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        return match status {
            Ok(s) if s.success() => Ok(()),
            Ok(s) => Err(format!("Could not open the download (gio open {s})")),
            Err(e) => Err(format!("Could not open the download: {e}")),
        };
    }
    Err("Could not open the download: neither xdg-open nor gio found".into())
}