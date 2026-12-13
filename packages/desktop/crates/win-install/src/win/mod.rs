//! The install's registration on Windows: what `register` writes, `refresh` updates after an
//! update, and `unregister` takes away.

use std::path::{Path, PathBuf};
use std::time::Duration;

use crate::product::LEGACY_RUNE_ID;
use crate::{DEV_ID, EXE, LOCAL_ID, OPENCODE_SCHEME, Product};

mod electron;
pub(crate) mod folders;
mod location;
mod process;
pub(crate) mod ready;
mod receipt;
mod registry;
mod scheme;
mod shortcut;

pub use location::InstallLocation;
pub use process::{close_running, file_sha256, raw_command_line, running_under};
pub use ready::{
    LEGACY_READY_GRACE, ReadyOwner, ReadySweepContext, StageReceipt, bundle_version,
    clear_stage_receipt, is_superseded_version, parse_ready_owner, process_gone, read_stage_receipt,
    should_retire_legacy_staged, should_retire_ready, stage_receipt_path, strip_prefix_ci,
    write_stage_receipt,
};
pub use receipt::{RECEIPT, has_receipt, installed_by_setup, write_receipt};
use scheme::{SchemeWrite, may_write_scheme, same_path};

/// Where the setup installs `p` by default: `%LOCALAPPDATA%\Programs\<folder>`.
pub fn default_root(p: &Product) -> Option<PathBuf> {
    Some(folders::user_programs()?.join(p.folder()))
}

/// Other builds of the app installed for the user, which share its settings and caches.
pub fn other_installs(p: &Product) -> Vec<String> {
    registry::other_entries(p)
}

/// The root `p`'s uninstall entry names, when it's installed.
pub fn installed_root(p: &Product) -> Option<PathBuf> {
    registry::entry_root(p.id())
}

/// Resolves the effective registered `Product` owning `root`: returns `p` when `p` is registered
/// at `root`, or the legacy `OpenCode (Rune)` product when an updated `DEV_ID` binary runs from a
/// coexisting or un-adopted legacy Rune install at `root`.
pub fn registered_product_for_root(p: &Product, root: &Path) -> Option<Product> {
    if installed_root(p).as_deref().is_some_and(|r| same_path(r, root)) {
        return Some(p.clone());
    }
    if p.id() == DEV_ID && registry::entry_root(LEGACY_RUNE_ID).as_deref().is_some_and(|r| same_path(r, root)) {
        return Some(legacy_rune_product(p.version()));
    }
    None
}

/// Only builds with a separate scheme give up a legacy claim to `opencode://`.
fn hand_back_legacy_scheme(p: &Product) -> Option<String> {
    if p.scheme().eq_ignore_ascii_case(OPENCODE_SCHEME) {
        return None;
    }
    registry::hand_back_opencode()
}

/// Registers the install at `root`: the Start menu shortcut (and, when asked, the desktop
/// shortcut), the uninstall entry, the app's URL scheme and its notification identity. Only the
/// setup and the updater write registration; at launch the registered install only puts its own
/// scheme back when it went missing (`repair_scheme`). Returns what it
/// changed besides, for the log: `opencode://` handed back when an earlier build had taken it.
pub fn register(p: &Product, root: &Path, desktop_shortcut: bool) -> Result<Vec<String>, String> {
    let exe = root.join(EXE);
    if !exe.is_file() {
        return Err(format!("{} has no {EXE}", root.display()));
    }
    let clsid = p.toast_activator();
    let workdir = folders::profile().unwrap_or_else(|| root.to_path_buf());
    let start = folders::programs().ok_or("no Start menu folder")?.join(link_name(p));
    shortcut::create(&start, &exe, p.id(), Some(clsid.as_str()), p.name(), &workdir)?;
    if desktop_shortcut {
        let desktop = folders::desktop().ok_or("no Desktop folder")?.join(link_name(p));
        shortcut::create(&desktop, &exe, p.id(), Some(clsid.as_str()), p.name(), &workdir)?;
    }
    registry::write_entry(p, root, size_kb(root))?;
    registry::write_scheme(p.scheme(), p.name(), &exe)?;
    registry::write_identity(p, root)?;
    let done = hand_back_legacy_scheme(p).into_iter().collect();
    folders::associations_changed();
    Ok(done)
}

fn legacy_rune_product(version: &str) -> Product {
    Product::from_build(Some("OpenCode (Rune)"), Some(LEGACY_RUNE_ID), Some("dev"), Some("opencode-rune"), version)
}

/// Ownership state of `root` during post-update `refresh`.
enum RefreshOwner {
    /// `p` is already registered at `root` (normal in-place refresh).
    RegisteredHere,
    /// `p` is `DEV_ID`, legacy `anomaly.opencode-rune` owns `root`, and no other live `DEV_ID`
    /// install owns the official Dev identity elsewhere (safe one-time adoption).
    AdoptLegacyRune,
    /// `p` is `DEV_ID`, legacy `anomaly.opencode-rune` owns `root`, AND a separate live `DEV_ID`
    /// install already owns `ai.opencode.desktop.dev` at another path — refresh the legacy
    /// registration in place so neither copy is displaced or orphaned.
    CoexistWithLegacyRune,
    /// Portable copy or unregistered development build.
    Unregistered,
}

fn classify_refresh_owner(p: &Product, root: &Path) -> RefreshOwner {
    let dev_root = installed_root(p);
    if dev_root.as_deref().is_some_and(|r| same_path(r, root)) {
        return RefreshOwner::RegisteredHere;
    }
    if p.id() == DEV_ID && registry::entry_root(LEGACY_RUNE_ID).is_some_and(|r| same_path(&r, root)) {
        let other_live_rune_dev = dev_root
            .as_deref()
            .is_some_and(|r| r.is_absolute() && r.join(EXE).is_file());
        let live_electron_dev = electron::ChannelSpec::for_id(DEV_ID).is_some_and(|spec| {
            electron::find_electron_root(spec, default_root(p).as_deref(), None)
                .is_some_and(|r| !same_path(&r, root) || r.join(spec.exe).is_file())
        });
        return if other_live_rune_dev || live_electron_dev {
            RefreshOwner::CoexistWithLegacyRune
        } else {
            RefreshOwner::AdoptLegacyRune
        };
    }
    RefreshOwner::Unregistered
}

/// Retires a legacy `OpenCode (Rune)` (`anomaly.opencode-rune`) registration at `root` after
/// `OpenCode Dev` (`ai.opencode.desktop.dev`) has already been registered for that install folder:
/// retargets taskbar pins in place to `p`, then removes the old Start menu/Desktop shortcuts,
/// uninstall entry, `opencode-rune://` scheme, and notification identity.
pub(super) fn retire_legacy_rune(p: &Product, root: &Path) -> Vec<String> {
    let mut done = Vec::new();
    let legacy = legacy_rune_product("");
    let exe = root.join(EXE);
    if exe.is_file()
        && let Some(dir) = folders::taskbar_pins()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        let clsid = p.toast_activator();
        let workdir = folders::profile().unwrap_or_else(|| root.to_path_buf());
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
                && shortcut::target_of(&path).is_some_and(|t| same_path(&t, &exe))
                && let Err(e) = shortcut::create(&path, &exe, p.id(), Some(clsid.as_str()), p.name(), &workdir)
            {
                done.push(format!("legacy migration warning: {e}"));
            }
        }
    }
    for link in [folders::programs(), folders::desktop()]
        .into_iter()
        .flatten()
        .map(|dir| dir.join(link_name(&legacy)))
    {
        if shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe)) && std::fs::remove_file(&link).is_ok() {
            done.push(format!("removed {}", link.display()));
        }
    }
    done.extend(registry::remove_entry(&legacy));
    done.extend(registry::remove_scheme_if_ours(legacy.scheme(), root));
    done.extend(registry::remove_identity(&legacy));
    if clear_notifications(&legacy) {
        done.push(format!("cleared {}'s notifications from the notification center", legacy.id()));
    }
    folders::associations_changed();
    done
}

fn refresh_registered(p: &Product, root: &Path) -> Result<Vec<String>, String> {
    registry::write_entry(p, root, size_kb(root))?;
    registry::write_identity(p, root)?;
    let exe = root.join(EXE);
    let mut refreshed_links = false;
    if exe.is_file() {
        let clsid = p.toast_activator();
        for link in [folders::programs(), folders::desktop()]
            .into_iter()
            .flatten()
            .map(|dir| dir.join(link_name(p)))
        {
            if shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe)) {
                shortcut::stamp_toast_clsid(&link, clsid.as_str())?;
                refreshed_links = true;
            }
        }
    }
    let done: Vec<String> = hand_back_legacy_scheme(p).into_iter().collect();
    if !done.is_empty() || refreshed_links {
        folders::associations_changed();
    }
    Ok(done)
}

/// After an update put a new version in `root`: its version and size in Apps & features, its
/// notification identity, its existing Start menu / Desktop shortcuts' `ToastActivatorCLSID`,
/// and `opencode://` handed back if an earlier build took it. Migrates an existing legacy
/// `OpenCode (Rune)` dev install at `root` to `OpenCode Dev` only when no other live
/// `OpenCode Dev` install owns the identity, keeping the legacy registration intact until the
/// replacement registration succeeds. Does nothing for unregistered copies.
pub fn refresh(p: &Product, root: &Path) -> Result<Vec<String>, String> {
    match classify_refresh_owner(p, root) {
        RefreshOwner::RegisteredHere => refresh_registered(p, root),
        RefreshOwner::AdoptLegacyRune => {
            let exe = root.join(EXE);
            let legacy = legacy_rune_product(p.version());
            let had_desktop_link = folders::desktop()
                .map(|dir| dir.join(link_name(&legacy)))
                .is_some_and(|link| shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe)));
            // Write the new `OpenCode Dev` registration first (distinct keys and shortcut names);
            // only retire the legacy `OpenCode (Rune)` registration once replacement succeeds.
            let mut done = register(p, root, had_desktop_link)?;
            done.extend(retire_legacy_rune(p, root));
            Ok(done)
        }
        RefreshOwner::CoexistWithLegacyRune => {
            let legacy = legacy_rune_product(p.version());
            refresh_registered(&legacy, root)
        }
        RefreshOwner::Unregistered => Ok(Vec::new()),
    }
}

/// Where a running copy stands: the registered install (`root` is its folder), which the setup
/// named for toasts, or another copy (a zip, a build folder, a harness run). It only reads: a
/// launch writes no registration, so a copy's toasts show under whatever the setup (or, for a
/// proof, its script) registered for its id. Call it off the UI thread, after the first frame.
pub fn settle_identity(p: &Product, root: &Path) -> Identity {
    if installed_root(p).is_some_and(|r| same_path(&r, root)) {
        return Identity::Installed;
    }
    Identity::Copy
}

/// The registered install's URL scheme, put back when it went missing or now starts another
/// program, as OpenCode Desktop registers its scheme at every launch
/// (`app.setAsDefaultProtocolClient`) besides its installer. Only the install the uninstall entry
/// names writes it, under its own name and outside a scratch `RUNE_DIRS_ROOT` run: another copy
/// (a zip, a build folder, a harness run, the exe renamed) never touches the user's registration
/// (`scheme::may_write_scheme`). Returns what it changed, for the log. Call it off the UI thread.
pub fn repair_scheme(p: &Product, root: &Path) -> Option<String> {
    let exe = root.join(EXE);
    let running = std::env::current_exe().ok();
    let dirs_root = std::env::var_os("RUNE_DIRS_ROOT");
    let entry_root = installed_root(p);
    let command = registry::scheme_command(p.scheme());
    let write = SchemeWrite {
        exe_name: running.as_deref().and_then(Path::file_name),
        dirs_root: dirs_root.as_deref(),
        entry_root: entry_root.as_deref(),
        root,
        exe_present: exe.is_file(),
        command: command.as_deref(),
    };
    if !may_write_scheme(&write) {
        return None;
    }
    registry::write_scheme(p.scheme(), p.name(), &exe).ok()?;
    folders::associations_changed();
    Some(format!("pointed {}:// at {}", p.scheme(), exe.display()))
}

/// What `settle_identity` found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Identity {
    /// The registered install: its scheme and toast identity are the setup's.
    Installed,
    /// Another copy.
    Copy,
}

/// Takes away everything `register` wrote outside `root`: the shortcuts (and a taskbar pin to the
/// app), the uninstall entry, the app's scheme while it still points into `root`, `opencode://`
/// when an earlier build had taken it, and the notification identity and toasts. Returns what it
/// changed, for the log.
pub fn unregister(p: &Product, root: &Path) -> Vec<String> {
    let mut done = Vec::new();
    let exe = root.join(EXE);
    let links = [folders::programs(), folders::desktop(), folders::taskbar_pins()];
    for link in links.into_iter().flatten().map(|dir| dir.join(link_name(p))) {
        let ours = shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe));
        if ours && std::fs::remove_file(&link).is_ok() {
            done.push(format!("removed {}", link.display()));
        }
    }
    done.extend(registry::remove_entry(p));
    let removed_scheme = registry::remove_scheme_if_ours(p.scheme(), root);
    let restore_opencode = removed_scheme.is_some() && p.scheme().eq_ignore_ascii_case(OPENCODE_SCHEME);
    done.extend(removed_scheme);
    if restore_opencode {
        done.extend(registry::restore_opencode_if_missing());
    }
    done.extend(hand_back_legacy_scheme(p));
    done.extend(registry::remove_identity(p));
    if clear_notifications(p) {
        done.push(format!("cleared {}'s notifications from the notification center", p.id()));
    }
    folders::associations_changed();
    done
}

/// Takes the app's toasts out of the notification center, which keeps them after the app goes.
fn clear_notifications(p: &Product) -> bool {
    use windows::UI::Notifications::ToastNotificationManager;
    let id = windows::core::HSTRING::from(p.id());
    ToastNotificationManager::History().and_then(|h| h.ClearWithId(&id)).is_ok()
}

fn clear_readonly_tree(root: &Path) {
    use std::os::windows::fs::MetadataExt as _;
    let mut stack = vec![(root.to_path_buf(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(meta) = std::fs::symlink_metadata(&dir) else { continue };
        if depth > 32 || meta.file_type().is_symlink() || meta.file_attributes() & 0x0400 != 0 {
            continue;
        }
        let mut perms = meta.permissions();
        if perms.readonly() {
            perms.set_readonly(false);
            std::fs::set_permissions(&dir, perms).ok();
        }
        let Ok(entries) = std::fs::read_dir(&dir) else { continue };
        for entry in entries.flatten() {
            let path = entry.path();
            let Ok(m) = std::fs::symlink_metadata(&path) else { continue };
            if m.file_type().is_symlink() || m.file_attributes() & 0x0400 != 0 {
                continue;
            }
            let mut p = m.permissions();
            if p.readonly() {
                p.set_readonly(false);
                std::fs::set_permissions(&path, p).ok();
            }
            if m.is_dir() {
                stack.push((path, depth + 1));
            }
        }
    }
}

/// Removes `dir` and everything in it, clearing Windows read-only attributes and retrying while a
/// scanner or an exiting process still holds a file. True once it's gone.
pub fn remove_dir(dir: &Path) -> bool {
    let mut cleared = false;
    for _ in 0..40 {
        match std::fs::remove_dir_all(dir) {
            Ok(()) => return true,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return true,
            Err(_) => {
                if !cleared {
                    clear_readonly_tree(dir);
                    cleared = true;
                }
                std::thread::sleep(Duration::from_millis(250));
            }
        }
    }
    false
}

fn link_name(p: &Product) -> String {
    if p.id() == LOCAL_ID {
        format!("{} (Local).lnk", p.name())
    } else {
        format!("{}.lnk", p.name())
    }
}

/// What the install takes on disk, for Apps & features.
fn size_kb(root: &Path) -> u32 {
    fn walk(dir: &Path) -> u64 {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|e| match e.file_type() {
                Ok(ft) if ft.is_symlink() => 0,
                Ok(ft) if ft.is_dir() => walk(&e.path()),
                Ok(_) => e.metadata().map_or(0, |m| m.len()),
                Err(_) => 0,
            })
            .sum()
    }
    u32::try_from(walk(root) / 1024).unwrap_or(u32::MAX)
}
