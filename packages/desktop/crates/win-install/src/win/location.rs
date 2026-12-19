//! OpenCode install destination resolution and Electron / legacy-Rune channel ownership checks,
//! delegating core path-safety validation to `rune_update::win_install::checked_path_for`.

use std::io;
use std::path::{Path, PathBuf};
use std::time::Duration;

use ru::scheme::same_path;
use rune_update::win_install as ru;

use super::{default_root, electron, installed_root, other_installs};
use crate::product::LEGACY_RUNE_ID;
use crate::{DEV_ID, EXE, Product};

#[derive(Clone)]
enum InstallMode {
    SideBySide,
    Official {
        spec: electron::ChannelSpec,
    },
    ReplaceElectron {
        spec: electron::ChannelSpec,
        old_root: PathBuf,
    },
    AdoptLegacyRune {
        spec: electron::ChannelSpec,
    },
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
        let pspec = p.to_spec();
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
                return if updated {
                    Ok(None)
                } else {
                    Err("no folder to install in".into())
                };
            };
            let resolved = ru::checked_path_for(&pspec, target)?;
            let mode = InstallMode::SideBySide;
            validate_location(p, &pspec, &resolved, &mode)?;
            return Ok(Some(Self {
                root: target.to_owned(),
                mode,
            }));
        };
        let registered =
            installed_root(p).filter(|root| root.is_absolute() && root.join(EXE).is_file());
        let electron = electron::find_electron_root(spec, default.as_deref(), dir);
        let legacy_rune = (p.id() == DEV_ID && registered.is_none() && electron.is_none())
            .then(|| ru::registry::entry_root(LEGACY_RUNE_ID))
            .flatten()
            .filter(|root| root.is_absolute() && root.join(EXE).is_file());
        let existing = registered
            .as_deref()
            .or(electron.as_deref())
            .or(legacy_rune.as_deref());
        let target = if updated {
            dir.or(existing)
                .or_else(|| default.as_deref().filter(|root| root.join(EXE).is_file()))
        } else {
            dir.or(existing).or(default.as_deref())
        };
        let Some(target) = target else {
            return if updated {
                Ok(None)
            } else {
                Err("no folder to install in".into())
            };
        };
        let mut root = ru::checked_path_for(&pspec, target)?;
        if electron::is_shared(&root) {
            root = ru::checked_path_for(
                &pspec,
                default.as_deref().ok_or("no per-user programs folder")?,
            )?;
        }
        let mode = if let Some(old) = electron {
            InstallMode::ReplaceElectron {
                spec,
                old_root: ru::checked_path_for(&pspec, &old)?,
            }
        } else if legacy_rune
            .as_deref()
            .is_some_and(|old| same_path(old, &root))
        {
            InstallMode::AdoptLegacyRune { spec }
        } else {
            InstallMode::Official { spec }
        };
        validate_location(p, &pspec, &root, &mode)?;
        Ok(Some(Self { root, mode }))
    }

    pub fn revalidate(&self, p: &Product) -> Result<(), String> {
        let pspec = p.to_spec();
        let root = ru::checked_path_for(&pspec, &self.root)?;
        validate_location(p, &pspec, &root, &self.mode)
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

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
        !electron::running_for_install(&self.root, self.old_exe().as_deref()).is_empty()
    }

    pub fn close_running(&self, grace: Duration, send_wm_close: bool) -> bool {
        electron::close_for_install(&self.root, self.old_exe().as_deref(), grace, send_wm_close)
    }

    pub fn finish(
        &self,
        p: &Product,
        desktop_written: bool,
        log: &dyn Fn(&str),
    ) -> Result<(), String> {
        match &self.mode {
            InstallMode::SideBySide => Ok(()),
            InstallMode::Official { spec } => {
                electron::finish(*spec, p, &self.root, None, desktop_written, log)
            }
            InstallMode::ReplaceElectron { spec, old_root } => electron::finish(
                *spec,
                p,
                &self.root,
                Some(old_root.as_path()),
                desktop_written,
                log,
            ),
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

fn validate_location(
    p: &Product,
    pspec: &ru::ProductSpec,
    root: &Path,
    mode: &InstallMode,
) -> Result<(), String> {
    if root.ancestors().any(electron::is_shared) {
        return Err(if matches!(mode, InstallMode::SideBySide) {
            "Cannot install into the shared Electron directory.".into()
        } else {
            "The destination overlaps another OpenCode install.".into()
        });
    }
    if let InstallMode::ReplaceElectron { old_root, .. } = mode {
        let old = ru::checked_path_for(pspec, old_root)?;
        if !same_path(&old, root) && (inside(&old, root) || inside(root, &old)) {
            return Err("The destination overlaps another OpenCode install.".into());
        }
    }
    let allow_legacy_rune = matches!(mode, InstallMode::AdoptLegacyRune { .. });
    if owned_by_other_channel(p, root, allow_legacy_rune) {
        return Err(format!(
            "{} belongs to another OpenCode install.",
            root.display()
        ));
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
    if root
        .try_exists()
        .map_err(|e| format!("{}: {e}", root.display()))?
        && !root.join(EXE).is_file()
        && !root.join(spec.exe).is_file()
        && std::fs::read_dir(root)
            .map_err(|e| format!("{}: {e}", root.display()))?
            .next()
            .is_some()
    {
        return Err(format!(
            "{} is not an empty folder or an OpenCode install.",
            root.display()
        ));
    }
    Ok(())
}

fn owned_by_other_channel(p: &Product, root: &Path, allow_legacy_rune: bool) -> bool {
    let other_rune = other_installs(p).into_iter().any(|id| {
        if allow_legacy_rune && id == LEGACY_RUNE_ID {
            return false;
        }
        let Some(loc) = ru::registry::entry_root(&id) else {
            return false;
        };
        let actual = physical(&loc).ok();
        let live =
            loc.join(EXE).is_file() || actual.as_deref().is_some_and(|dir| dir.join(EXE).is_file());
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

fn physical(path: &Path) -> io::Result<PathBuf> {
    for base in path.ancestors() {
        match std::fs::symlink_metadata(base) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(e),
            Ok(_) => {}
        }
        let full = base.canonicalize()?;
        let text = full
            .to_str()
            .ok_or_else(|| io::Error::other("invalid Unicode in install path"))?;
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
