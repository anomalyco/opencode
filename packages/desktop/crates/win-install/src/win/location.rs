//! Select and validate the directories a per-user setup may replace.

use std::io;
use std::os::windows::fs::MetadataExt as _;
use std::path::{Component, Path, PathBuf, Prefix};
use std::time::Duration;

use super::{default_root, electron, folders, installed_root, process, registry, scheme::same_path};
use crate::product::LEGACY_RUNE_ID;
use crate::{DEV_ID, EXE, Product, STABLE_ID};

/// Mutually exclusive installation and migration mode resolved before closing or swapping.
#[derive(Clone)]
enum InstallMode {
    /// Side-by-side channel (beta, PR, or local) that never replaces an Electron per-user install.
    SideBySide,
    /// Official channel (`OpenCode` or `OpenCode Dev`) installing fresh or updating in place with
    /// no Electron install or legacy Rune registration to migrate.
    Official { spec: electron::ChannelSpec },
    /// Official channel replacing an existing Electron install (`OpenCode.exe` or `OpenCode Dev.exe`).
    ReplaceElectron { spec: electron::ChannelSpec, old_root: PathBuf },
    /// Official `OpenCode Dev` adopting an existing legacy `OpenCode (Rune)` install in place.
    AdoptLegacyRune { spec: electron::ChannelSpec },
}

/// The destination plus the mutually exclusive migration mode resolved before closing or swapping.
#[derive(Clone)]
pub struct InstallLocation {
    root: PathBuf,
    mode: InstallMode,
}

impl InstallLocation {
    /// `None` means Electron launched a queued update after the user uninstalled the app.
    pub fn resolve(p: &Product, dir: Option<&Path>, updated: bool) -> Result<Option<Self>, String> {
        let default = default_root(p);
        let Some(spec) = electron::ChannelSpec::for_id(p.id()) else {
            let registered = updated
                .then(|| installed_root(p))
                .flatten()
                .filter(|root| root.is_absolute() && root.join(EXE).is_file());
            let target = if updated {
                dir.or(registered.as_deref())
                    .or_else(|| default.as_deref().filter(|root| root.join(EXE).is_file()))
            } else {
                dir.or(default.as_deref())
            };
            let Some(target) = target else {
                return if updated { Ok(None) } else { Err("no folder to install in".into()) };
            };
            let resolved = checked_path(target)?;
            let mode = InstallMode::SideBySide;
            validate_location(p, &resolved, &mode)?;
            return Ok(Some(Self { root: target.to_owned(), mode }));
        };
        let registered = installed_root(p)
            .filter(|root| root.is_absolute() && root.join(EXE).is_file());
        let electron = electron::find_electron_root(spec, default.as_deref(), dir);
        let legacy_rune = (p.id() == DEV_ID && registered.is_none() && electron.is_none())
            .then(|| registry::entry_root(LEGACY_RUNE_ID))
            .flatten()
            .filter(|root| root.is_absolute() && root.join(EXE).is_file());
        let existing = registered.as_deref().or(electron.as_deref()).or(legacy_rune.as_deref());
        let target = if updated {
            dir.or(existing)
                .or_else(|| default.as_deref().filter(|root| root.join(EXE).is_file()))
        } else {
            dir.or(existing).or(default.as_deref())
        };
        let Some(target) = target else {
            return if updated { Ok(None) } else { Err("no folder to install in".into()) };
        };
        let mut root = checked_path(target)?;
        if electron::is_shared(&root) {
            root = checked_path(default.as_deref().ok_or("no per-user programs folder")?)?;
        }
        let mode = if let Some(old) = electron {
            InstallMode::ReplaceElectron { spec, old_root: checked_path(&old)? }
        } else if legacy_rune.as_deref().is_some_and(|old| same_path(old, &root)) {
            InstallMode::AdoptLegacyRune { spec }
        } else {
            InstallMode::Official { spec }
        };
        validate_location(p, &root, &mode)?;
        Ok(Some(Self { root, mode }))
    }

    /// Re-check path safety and channel ownership under `setup.lock` before closing or swapping,
    /// in case another channel installed or the folder changed while the wizard was open.
    pub fn revalidate(&self, p: &Product) -> Result<(), String> {
        let root = checked_path(&self.root)?;
        validate_location(p, &root, &self.mode)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Whether the swap must write `install.json` atomically before retiring the previous install.
    pub fn atomic_receipt(&self) -> bool {
        !matches!(self.mode, InstallMode::SideBySide)
    }

    fn old_exe(&self) -> Option<PathBuf> {
        match &self.mode {
            InstallMode::ReplaceElectron { spec, old_root } if !same_path(old_root, &self.root) => {
                Some(old_root.join(spec.exe))
            }
            _ => None,
        }
    }

    pub fn running(&self) -> bool {
        !process::running_for_install(&self.root, self.old_exe().as_deref()).is_empty()
    }

    pub fn close_running(&self, grace: Duration, send_wm_close: bool) -> bool {
        process::close_for_install(&self.root, self.old_exe().as_deref(), grace, send_wm_close)
    }

    /// Called only after the setup wrote the receipt and Windows registration.
    pub fn finish(&self, p: &Product, desktop_written: bool, log: &dyn Fn(&str)) -> Result<(), String> {
        match &self.mode {
            InstallMode::SideBySide => Ok(()),
            InstallMode::Official { spec } => {
                electron::finish(*spec, p, &self.root, None, desktop_written, log)
            }
            InstallMode::ReplaceElectron { spec, old_root } => {
                electron::finish(*spec, p, &self.root, Some(old_root.as_path()), desktop_written, log)
            }
            InstallMode::AdoptLegacyRune { spec } => {
                electron::finish(*spec, p, &self.root, None, desktop_written, log)?;
                for line in super::retire_legacy_rune(p, &self.root) {
                    log(&line);
                }
                Ok(())
            }
        }
    }
}

fn validate_location(p: &Product, root: &Path, mode: &InstallMode) -> Result<(), String> {
    if root.ancestors().any(electron::is_shared) {
        return Err(if matches!(mode, InstallMode::SideBySide) {
            "Cannot install into the shared Electron directory.".into()
        } else {
            "The destination overlaps another OpenCode install.".into()
        });
    }
    if let InstallMode::ReplaceElectron { old_root, .. } = mode {
        let old = checked_path(old_root)?;
        if !same_path(&old, root) && (inside(&old, root) || inside(root, &old)) {
            return Err("The destination overlaps another OpenCode install.".into());
        }
    }
    let allow_legacy_rune = matches!(mode, InstallMode::AdoptLegacyRune { .. });
    if owned_by_other_channel(p, root, allow_legacy_rune) {
        return Err(format!("{} belongs to another OpenCode install.", root.display()));
    }
    match mode {
        InstallMode::SideBySide => Ok(()),
        InstallMode::Official { spec }
        | InstallMode::ReplaceElectron { spec, .. }
        | InstallMode::AdoptLegacyRune { spec } => check_channel_contents(*spec, root),
    }
}

fn inside(path: &Path, base: &Path) -> bool {
    path.ancestors().any(|parent| same_path(parent, base))
}

fn overlaps_path(loc: &Path, actual: Option<&Path>, root: &Path) -> bool {
    inside(loc, root)
        || inside(root, loc)
        || actual.is_some_and(|dir| inside(dir, root) || inside(root, dir))
}

fn check_channel_contents(spec: electron::ChannelSpec, root: &Path) -> Result<(), String> {
    // The swap retires the whole old directory. An explicit /D= must not retire an
    // unrelated application's files (including a directory containing multiple channels).
    if root.try_exists().map_err(|e| format!("{}: {e}", root.display()))?
        && !root.join(EXE).is_file()
        && !root.join(spec.exe).is_file()
        && std::fs::read_dir(root)
            .map_err(|e| format!("{}: {e}", root.display()))?
            .next()
            .is_some()
    {
        return Err(format!("{} is not an empty folder or an OpenCode install.", root.display()));
    }
    Ok(())
}

/// Refuse installing into or overlapping another channel's live install
/// (including another channel's live Electron install).
fn owned_by_other_channel(p: &Product, root: &Path, allow_legacy_rune: bool) -> bool {
    let other_rune = registry::other_entries(p).into_iter().any(|id| {
        if allow_legacy_rune && id == LEGACY_RUNE_ID {
            return false;
        }
        let Some(loc) = registry::entry_root(&id) else {
            return false;
        };
        let actual = physical(&loc).ok();
        let live = loc.join(EXE).is_file() || actual.as_deref().is_some_and(|dir| dir.join(EXE).is_file());
        live && overlaps_path(&loc, actual.as_deref(), root)
    });
    if other_rune {
        return true;
    }
    electron::CHANNELS
        .iter()
        .copied()
        .filter(|spec| spec.app_id != p.id())
        .any(|spec| {
            root.join(spec.exe).is_file()
                || electron::find_electron_root(spec, None, Some(root)).is_some_and(|loc| {
                    let actual = physical(&loc).ok();
                    overlaps_path(&loc, actual.as_deref(), root)
                })
        })
}

fn has_unsafe_components(path: &Path) -> bool {
    path.file_name().is_none()
        || path.components().any(|c| match c {
            Component::Normal(name) => {
                let name = name.to_string_lossy();
                name.ends_with(['.', ' ']) || name.contains(':')
            }
            Component::Prefix(prefix) => match prefix.kind() {
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) => false,
                Prefix::UNC(server, share) | Prefix::VerbatimUNC(server, share) => {
                    [server, share].into_iter().any(|part| {
                        let part = part.to_string_lossy();
                        part.ends_with(['.', ' ']) || part.contains(':')
                    })
                }
                _ => true,
            },
            Component::ParentDir => true,
            _ => false,
        })
}

/// Expand existing junctions and short names, including when setup must create the last few
/// directories. Keep ordinary DOS/UNC paths for process image matching, shortcuts and registry.
fn physical(path: &Path) -> io::Result<PathBuf> {
    for base in path.ancestors() {
        match std::fs::symlink_metadata(base) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let full = base.canonicalize()?;
        let text = full.to_str().ok_or_else(|| io::Error::other("invalid Unicode in install path"))?;
        let mut plain = match text.strip_prefix(r"\\?\UNC\") {
            Some(unc) => PathBuf::from(format!(r"\\{unc}")),
            None => PathBuf::from(text.strip_prefix(r"\\?\").unwrap_or(text)),
        };
        if path != base {
            plain.push(path.strip_prefix(base).map_err(io::Error::other)?);
        }
        return Ok(plain);
    }
    Err(io::Error::other("no existing volume for install folder"))
}

/// Never swap, stage into or remove a folder that contains, or is within, Electron's profile.
/// Compare both the selected spelling and its physical location (a junction or 8.3 alias).
pub(super) fn checked_path(raw: &Path) -> Result<PathBuf, String> {
    let bad = || format!("Unsafe install folder: {}", raw.display());
    // Reject relative /D=, parent traversal, trailing dots/spaces, and non-drive ADS colons
    // before std::path::absolute normalizes or resolves them away.
    if raw.as_os_str().is_empty()
        || !raw.is_absolute()
        || has_unsafe_components(raw)
        || raw.to_string_lossy().trim_end_matches(['\\', '/']).ends_with(['.', ' '])
    {
        return Err(bad());
    }
    let path = std::path::absolute(raw).map_err(|_| bad())?;
    if !path.is_absolute() || has_unsafe_components(&path) {
        return Err(bad());
    }
    if std::fs::symlink_metadata(&path)
        .is_ok_and(|m| m.file_attributes() & windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT.0 != 0)
    {
        return Err(bad());
    }
    let resolved = physical(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    if !resolved.is_absolute() || resolved.file_name().is_none() {
        return Err(bad());
    }
    // Known folders also cover redirected profiles. Check the environment spelling when it
    // differs; neither source may override the protection provided by the other.
    for (known, var) in [
        (folders::profile(), "USERPROFILE"),
        (folders::local_app_data(), "LOCALAPPDATA"),
        (folders::roaming_app_data(), "APPDATA"),
    ] {
        let env = std::env::var_os(var).map(PathBuf::from).filter(|p| p.is_absolute());
        if known.is_none() && env.is_none() {
            return Err(format!("cannot locate {var} to validate the install folder"));
        }
        for base in known.iter().chain(env.iter().filter(|base| known.as_ref() != Some(*base))) {
            let targets: Vec<PathBuf> = if var == "APPDATA" {
                vec![base.join(STABLE_ID), base.join(DEV_ID)]
            } else {
                vec![base.clone()]
            };
            for protected in targets {
                let actual = physical(&protected).map_err(|e| format!("cannot verify {}: {e}", protected.display()))?;
                if inside(&protected, &path)
                    || inside(&actual, &resolved)
                    || (var == "APPDATA" && (inside(&path, &protected) || inside(&resolved, &actual)))
                {
                    return Err(bad());
                }
            }
        }
    }
    if folders::protected_folders()
        .iter()
        .any(|p| inside(p, &path) || inside(p, &resolved))
    {
        return Err(bad());
    }
    Ok(resolved)
}
