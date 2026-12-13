//! The install's keys, all under `HKEY_CURRENT_USER`: its Apps & features entry, the app's URL
//! scheme, and its notification identity.

use std::path::{Path, PathBuf};

use windows_registry::CURRENT_USER;

use crate::product::LEGACY_RUNE_ID;
use crate::{DEV_ID, EXE, HOMEPAGE, OPENCODE_SCHEME, PUBLISHER, Product, STABLE_ID};
use super::scheme::same_path;

/// The toast icon the install folder ships (the release zip carries it beside the app).
pub const NOTIFICATION_ICON: &str = "notification-icon.png";

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";

pub(super) fn entry_key(id: &str) -> String {
    format!(r"{UNINSTALL}\{id}")
}

/// Apps & features' entry: the name, version, publisher, icon and size, and the app itself as
/// the uninstaller (`--uninstall`; `--quiet` for a silent one). The entry has no Modify or
/// Repair: the setup installs over an install.
pub fn write_entry(p: &Product, root: &Path, size_kb: u32) -> Result<(), String> {
    let key = CURRENT_USER.create(entry_key(p.id())).map_err(|e| format!("uninstall entry: {e}"))?;
    let exe = root.join(EXE);
    let exe = exe.to_string_lossy();
    let strings = [
        ("DisplayName", p.name().to_owned()),
        ("DisplayVersion", p.version().to_owned()),
        ("DisplayIcon", format!("{exe},0")),
        ("Publisher", PUBLISHER.to_owned()),
        ("InstallLocation", root.to_string_lossy().into_owned()),
        ("UninstallString", format!("\"{exe}\" --uninstall")),
        ("QuietUninstallString", format!("\"{exe}\" --uninstall --quiet")),
        ("URLInfoAbout", HOMEPAGE.to_owned()),
    ];
    for (name, value) in strings {
        key.set_string(name, value).map_err(|e| format!("uninstall entry {name}: {e}"))?;
    }
    for (name, value) in [("NoModify", 1), ("NoRepair", 1), ("EstimatedSize", size_kb)] {
        key.set_u32(name, value).map_err(|e| format!("uninstall entry {name}: {e}"))?;
    }
    Ok(())
}

/// Any official OpenCode channel ID (`ai.opencode.desktop`, `ai.opencode.desktop.*`) or
/// pre-consolidation Rune build ID (`anomaly.opencode-rune`, `anomaly.opencode-rune.*`).
fn in_family(name: &str) -> bool {
    name == STABLE_ID
        || name.strip_prefix("ai.opencode.desktop.").is_some_and(|rest| !rest.is_empty())
        || name.strip_prefix(LEGACY_RUNE_ID).is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

/// The uninstall entry keys for other builds installed for the user.
pub fn other_entries(p: &Product) -> Vec<String> {
    let Ok(key) = CURRENT_USER.open(UNINSTALL) else { return Vec::new() };
    let Ok(names) = key.keys() else { return Vec::new() };
    names.filter(|name| name != p.id() && in_family(name)).collect()
}

/// Whether an uninstall entry of any build of the app names `root` as its install location.
pub fn entry_at(root: &Path) -> bool {
    let Ok(key) = CURRENT_USER.open(UNINSTALL) else { return false };
    let Ok(names) = key.keys() else { return false };
    names
        .filter(|name| in_family(name))
        .any(|name| key.open(&name).and_then(|entry| entry.get_string("InstallLocation")).is_ok_and(|location| same_path(Path::new(&location), root)))
}

pub fn entry_root(id: &str) -> Option<PathBuf> {
    let location = CURRENT_USER.open(entry_key(id)).ok()?.get_string("InstallLocation").ok()?;
    (!location.is_empty()).then(|| PathBuf::from(location))
}

pub fn remove_entry(p: &Product) -> Option<String> {
    let key = entry_key(p.id());
    CURRENT_USER.open(&key).ok()?;
    CURRENT_USER.remove_tree(&key).ok().map(|()| format!("removed HKCU\\{key}"))
}

/// Points `scheme` at `exe`: a link on it starts the app with the link as its argument.
pub fn write_scheme(scheme: &str, name: &str, exe: &Path) -> Result<(), String> {
    let exe = exe.to_string_lossy();
    let key = CURRENT_USER.create(format!(r"Software\Classes\{scheme}")).map_err(|e| format!("{scheme}: {e}"))?;
    let err = |e: windows::core::Error| format!("{scheme}: {e}");
    key.set_string("", format!("URL:{name}")).map_err(err)?;
    key.set_string("URL Protocol", "").map_err(err)?;
    key.create("DefaultIcon").and_then(|k| k.set_string("", format!("\"{exe}\",0"))).map_err(err)?;
    key.create(r"shell\open\command").and_then(|k| k.set_string("", format!("\"{exe}\" \"%1\""))).map_err(err)?;
    Ok(())
}

/// `scheme`'s command (`shell\open\command`) when it's registered as a URL protocol; `None` for a
/// missing key or one without `URL Protocol`, which `repair_scheme` writes again.
pub fn scheme_command(scheme: &str) -> Option<String> {
    let key = CURRENT_USER.open(format!(r"Software\Classes\{scheme}")).ok()?;
    key.get_string("URL Protocol").ok()?;
    key.open(r"shell\open\command").and_then(|k| k.get_string("")).ok()
}

/// Removes `scheme` when it still starts a program in `root`; another app's (OpenCode Desktop
/// took `opencode` back) stays.
pub fn remove_scheme_if_ours(scheme: &str, root: &Path) -> Option<String> {
    let path = format!(r"Software\Classes\{scheme}");
    let command = CURRENT_USER.open(format!(r"{path}\shell\open\command")).ok()?.get_string("").ok()?;
    let root = root.to_string_lossy().trim_end_matches('\\').to_lowercase();
    // `starts_with(&format!("{root}\\"))` without building the prefix.
    if !command.to_lowercase().trim_start_matches('"').strip_prefix(root.as_str()).is_some_and(|rest| rest.starts_with('\\')) {
        return None;
    }
    CURRENT_USER.remove_tree(&path).ok().map(|()| format!("removed HKCU\\{path}"))
}

/// The name, icon, and COM toast activator Windows uses for the install's toasts
/// (`AppUserModelId\<id>` and `CLSID\<clsid>\LocalServer32`), which the app takes without
/// writing (`rune_notify::adopt`, `rune_notify::serve_activations`).
pub fn write_identity(p: &Product, root: &Path) -> Result<(), String> {
    let clsid = p.toast_activator();
    let key = CURRENT_USER.create(identity_key(p)).map_err(|e| format!("notification identity: {e}"))?;
    key.set_string("DisplayName", p.name()).map_err(|e| format!("notification identity name: {e}"))?;
    key.set_string("CustomActivator", clsid.as_str())
        .map_err(|e| format!("notification identity activator: {e}"))?;
    let icon = root.join(NOTIFICATION_ICON);
    if icon.is_file() {
        key.set_string("IconUri", icon.to_string_lossy()).map_err(|e| format!("notification identity icon: {e}"))?;
    } else {
        key.remove_value("IconUri").ok();
    }
    let exe = root.join(EXE);
    let exe = exe.to_string_lossy();
    CURRENT_USER
        .create(format!(r"Software\Classes\CLSID\{clsid}\LocalServer32"))
        .and_then(|k| k.set_string("", format!("\"{exe}\" --toast-activated")))
        .map_err(|e| format!("notification activator server: {e}"))?;
    Ok(())
}

fn identity_key(p: &Product) -> String {
    format!(r"Software\Classes\AppUserModelId\{}", p.id())
}

fn clsid_key(p: &Product) -> String {
    format!(r"Software\Classes\CLSID\{}", p.toast_activator())
}

fn live_registered_exe(id: &str) -> Option<PathBuf> {
    entry_root(id)
        .filter(|root| root.is_absolute())
        .map(|root| root.join(EXE))
        .filter(|exe| exe.is_file())
}

fn write_opencode_fallback() -> Option<(PathBuf, bool)> {
    let path = format!(r"Software\Classes\{OPENCODE_SCHEME}");
    if let Some(exe) = live_registered_exe(STABLE_ID) {
        let ok = write_scheme(OPENCODE_SCHEME, crate::default_name(Some("stable")), &exe).is_ok();
        return Some((exe, ok));
    }
    if let Some(exe) = live_registered_exe(DEV_ID) {
        let ok = write_scheme(OPENCODE_SCHEME, crate::default_name(Some("dev")), &exe).is_ok();
        return Some((exe, ok));
    }
    let official = opencode_desktop()?;
    let key = CURRENT_USER.create(&path).ok()?;
    let ok = key.set_string("", format!("URL:{OPENCODE_SCHEME}")).is_ok()
        && key.set_string("URL Protocol", "").is_ok()
        && key
            .create(r"shell\open\command")
            .and_then(|k| k.set_string("", format!("\"{}\" \"%1\"", official.display())))
            .is_ok();
    Some((official, ok))
}

/// Restores `opencode://` to another live official install (preferring `OpenCode`, then
/// `OpenCode Dev`, then Electron OpenCode Desktop) when the scheme key is currently absent.
pub fn restore_opencode_if_missing() -> Option<String> {
    if scheme_command(OPENCODE_SCHEME).is_some() {
        return None;
    }
    let path = format!(r"Software\Classes\{OPENCODE_SCHEME}");
    let (target, written) = write_opencode_fallback()?;
    Some(if written {
        format!("handed HKCU\\{path} back to {}", target.display())
    } else {
        format!("couldn't point HKCU\\{path} at {}", target.display())
    })
}

/// Gives `opencode://` back to a registered official install (`OpenCode` or `OpenCode Dev`) or
/// Electron OpenCode Desktop when an earlier or side-by-side build took it: the scheme still starts
/// an `opencode-desktop.exe` outside the live official installs or a program that's gone.
pub fn hand_back_opencode() -> Option<String> {
    let path = format!(r"Software\Classes\{OPENCODE_SCHEME}");
    let command = CURRENT_USER.open(format!(r"{path}\shell\open\command")).ok()?.get_string("").ok()?;
    let program = PathBuf::from(command.trim_start().trim_start_matches('"').split('"').next().unwrap_or_default().trim());
    let ours = program.file_name().is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(EXE));
    let stable_exe = live_registered_exe(STABLE_ID);
    let dev_exe = live_registered_exe(DEV_ID);
    if program.is_file() {
        if !ours {
            return None;
        }
        if stable_exe.as_deref().is_some_and(|exe| same_path(&program, exe))
            || dev_exe.as_deref().is_some_and(|exe| same_path(&program, exe))
        {
            return None;
        }
    }
    CURRENT_USER.remove_tree(&path).ok()?;
    let Some((target, written)) = write_opencode_fallback() else {
        return Some(format!("removed HKCU\\{path} (it started {})", program.display()));
    };
    Some(if written {
        format!("handed HKCU\\{path} back to {} (it started {})", target.display(), program.display())
    } else {
        format!("removed HKCU\\{path}; couldn't point it at {}", target.display())
    })
}

/// OpenCode Desktop's executable, from its Apps & features entry: OpenCode, then Beta, then Dev.
fn opencode_desktop() -> Option<PathBuf> {
    let uninstall = CURRENT_USER.open(UNINSTALL).ok()?;
    let rank = |exe: &Path| {
        let name = exe.file_name()?.to_str()?;
        ["opencode.exe", "opencode beta.exe", "opencode dev.exe"].iter().position(|known| name.eq_ignore_ascii_case(known))
    };
    uninstall
        .keys()
        .ok()?
        .filter_map(|name| uninstall.open(&name).ok()?.get_string("DisplayIcon").ok())
        .map(|icon| PathBuf::from(icon.trim().trim_matches('"').rsplit_once(',').map_or(icon.trim(), |(path, _)| path).trim_matches('"')))
        .filter(|exe| exe.is_file())
        .filter_map(|exe| Some((rank(&exe)?, exe)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, exe)| exe)
}

/// The identity the install registered for its toasts, and the notification settings Windows
/// keeps for it.
pub fn remove_identity(p: &Product) -> Vec<String> {
    [
        identity_key(p),
        clsid_key(p),
        format!(r"Software\Microsoft\Windows\CurrentVersion\Notifications\Settings\{}", p.id()),
    ]
    .into_iter()
    .filter(|key| CURRENT_USER.open(key).is_ok() && CURRENT_USER.remove_tree(key).is_ok())
    .map(|key| format!("removed HKCU\\{key}"))
    .collect()
}
