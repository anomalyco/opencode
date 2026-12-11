//! Migrate the per-user production install from packages/desktop/resources/windows/installer.nsh.
//! Only the stable Product selects this path; beta and dev own different files and registry keys.

use std::{
    fs, io,
    os::windows::fs::MetadataExt as _,
    path::{Path, PathBuf},
};

use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::core::HRESULT;
use windows_registry::CURRENT_USER;

use super::{folders, link_name, location::checked_path, registry, scheme::same_path, shortcut};
use crate::Product;

pub(super) const EXE: &str = "OpenCode.exe";
const UNINSTALLER: &str = "Uninstall OpenCode.exe";
const GUID: &str = "d074f30d-5f88-5885-b075-be1348cc7676";
const SHARED: &str = "@opencodedesktop";

pub(super) fn is_shared(path: &Path) -> bool {
    path.file_name().is_some_and(|name| name.eq_ignore_ascii_case(SHARED))
}

fn is_regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
}

fn shared_dir() -> Option<PathBuf> {
    Some(folders::user_programs()?.join(SHARED))
}

fn location(key: &str, value: &str) -> Option<String> {
    CURRENT_USER.open(key).ok()?.get_string(value).ok()
}

pub(super) fn find_electron_root(default: Option<&Path>, explicit: Option<&Path>) -> Option<PathBuf> {
    let uninstall = registry::entry_key(GUID);
    let from_icon = || {
        let icon = location(&uninstall, "DisplayIcon")?;
        let path = icon.trim().trim_end_matches(",0").trim().trim_matches('"');
        Some(Path::new(path).parent()?.to_owned())
    };
    let folder = |s: String| PathBuf::from(s.trim().trim_matches('"'));
    [
        location(&format!(r"Software\{GUID}"), "InstallLocation").map(folder),
        location(&uninstall, "InstallLocation").map(folder),
        from_icon(),
    ]
    .into_iter()
    .flatten()
    // A receipted, not-yet-registered Rune install can retry registration after the swap.
    // A stale GUID pointing at some other registered Rune channel cannot adopt it.
    .find(|root| {
        root.is_absolute()
            && (root.join(EXE).is_file() || (root.join(crate::EXE).is_file() && super::has_receipt(root) && !registry::entry_at(root)))
    })
    .or_else(|| {
        let shared = shared_dir().filter(|dir| is_regular_dir(dir));
        [explicit, default, shared.as_deref()]
            .into_iter()
            .flatten()
            .find(|root| root.join(EXE).is_file())
            .map(Path::to_owned)
    })
}

/// Repoint only links that still launch the old app. Users may rename taskbar pins.
fn retarget_links(p: &Product, root: &Path, old: Option<&Path>, desktop_written: bool, warn: &dyn Fn(&str)) {
    let new_exe = root.join(crate::EXE);
    let replaced = root.join(EXE);
    let old = old.map(|dir| dir.join(EXE));
    let clsid = p.toast_activator();
    let workdir = folders::profile().unwrap_or_else(|| root.to_owned());
    let retarget = |link: &Path, desktop| {
        if shortcut::target_of(link).is_some_and(|t| {
            same_path(&t, &replaced) || old.as_ref().is_some_and(|exe| same_path(&t, exe)) || (desktop && same_path(&t, &new_exe))
        }) {
            shortcut::create(link, &new_exe, p.id(), Some(clsid.as_str()), p.name(), &workdir)?;
        }
        Ok::<(), String>(())
    };
    if !desktop_written
        && let Some(dir) = folders::desktop()
        && let Err(e) = retarget(&dir.join(link_name(p)), true)
    {
        warn(&e);
    }
    if let Some(dir) = folders::taskbar_pins() {
        visit_entries(&dir, warn, &|entry| {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk")) {
                retarget(&path, false)?;
            }
            Ok(())
        });
    }
}

fn entries_if_present(dir: &Path) -> Result<impl Iterator<Item = io::Result<fs::DirEntry>>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("couldn't read {}: {e}", dir.display())),
    };
    Ok(entries.into_iter().flatten())
}

/// One locked pin or staging directory must not prevent migration of its siblings.
fn visit_entries(dir: &Path, warn: &dyn Fn(&str), visit: &dyn Fn(fs::DirEntry) -> Result<(), String>) {
    let entries = match entries_if_present(dir) {
        Ok(entries) => entries,
        Err(e) => return warn(&e),
    };
    for entry in entries {
        if let Err(e) = entry
            .map_err(|e| format!("couldn't read entry in {}: {e}", dir.display()))
            .and_then(visit)
        {
            warn(&e);
        }
    }
}

/// Remove only production's two files until every other channel has moved out.
fn leave_shared(dir: &Path) -> Result<(), String> {
    if !same_path(&checked_path(dir)?, dir) {
        return Err(format!("the shared install directory changed: {}", dir.display()));
    }
    let mut removed_prod_file = false;
    let mut errors = Vec::new();
    for name in [UNINSTALLER, EXE] {
        let file = dir.join(name);
        match fs::remove_file(&file) {
            Ok(()) => removed_prod_file = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("couldn't remove {}: {e}", file.display())),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    for entry in entries_if_present(dir)? {
        let name = entry.map_err(|e| e.to_string())?.file_name().to_string_lossy().to_ascii_lowercase();
        if name.ends_with(".exe") && (name.starts_with("opencode ") || name.starts_with("uninstall ")) {
            return Ok(());
        }
    }
    // Only recurse when this run actually removed a production executable; an empty-dir retry
    // uses non-recursive remove_dir so a concurrent sibling installer cannot lose newly dropped files.
    let retire = if removed_prod_file { fs::remove_dir_all(dir) } else { fs::remove_dir(dir) };
    match retire {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if !removed_prod_file && e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(e) => Err(format!("couldn't retire {}: {e}", dir.display())),
    }
}

/// Retry shared-folder retirement on later stable updates when an earlier run left production files
/// behind (e.g. temporarily locked) or an empty shared directory after the last channel left.
fn leftover_shared() -> Option<PathBuf> {
    let dir = shared_dir().filter(|dir| is_regular_dir(dir))?;
    let needs_cleanup = dir.join(EXE).is_file()
        || dir.join(UNINSTALLER).is_file()
        || entries_if_present(&dir).ok().is_some_and(|mut entries| entries.next().is_none());
    if !needs_cleanup {
        return None;
    }
    checked_path(&dir).ok().filter(|dir| is_shared(dir))
}

fn remove_stages(root: &Path, warn: &dyn Fn(&str)) {
    let Some((parent, name)) = root.parent().zip(root.file_name()) else {
        return;
    };
    let name = name.to_string_lossy().to_lowercase();
    let (staging, update) = (format!("{name}.staging"), format!("{name}.update-"));
    visit_entries(parent, warn, &|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if (name == staging || name.starts_with(&update)) && entry.file_type().map_err(|e| e.to_string())?.is_dir() {
            let path = entry.path();
            // An Electron staging directory is a real sibling, never a junction to other files.
            if same_path(&checked_path(&path)?, &path) && !super::remove_dir(&path) {
                return Err(format!("couldn't remove {}", path.display()));
            }
        }
        Ok(())
    });
}

pub(super) fn finish(p: &Product, root: &Path, old: Option<&Path>, desktop_written: bool, log: &dyn Fn(&str)) -> Result<(), String> {
    // Rune is registered. Retire the NSIS entry before removing the uninstaller it names.
    for key in [registry::entry_key(GUID), format!(r"Software\{GUID}")] {
        if let Err(e) = CURRENT_USER.remove_tree(&key)
            && ![ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|code| e.code() == HRESULT::from_win32(code.0))
        {
            return Err(format!("couldn't remove HKCU\\{key}: {e}"));
        }
    }
    let warn = |why: &str| log(&format!("Electron migration warning: {why}"));
    retarget_links(p, root, old, desktop_written, &warn);
    if root.file_name().is_some_and(|name| name.eq_ignore_ascii_case(crate::STABLE_ID)) || old.is_some_and(|old| same_path(old, root)) {
        remove_stages(root, &warn);
    }
    let shared = old
        .filter(|dir| is_shared(dir))
        .map(Path::to_owned)
        .or_else(leftover_shared);
    if let Some(shared) = shared
        && let Err(e) = leave_shared(&shared)
    {
        warn(&e);
    }
    folders::associations_changed();
    Ok(())
}
