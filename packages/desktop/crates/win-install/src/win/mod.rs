//! OpenCode (Rune) Windows install registration, legacy Rune adoption, and `opencode://`
//! hand-back layered over `rune_update::win_install`.

use std::path::{Path, PathBuf};
use std::time::Duration;

use rune_update::handoff::windows::PublishFailure;
pub use rune_update::tx::InstallLock;
use rune_update::tx::windows as tx_win;
use rune_update::win_install as ru;
use windows_registry::CURRENT_USER;

use crate::product::LEGACY_RUNE_ID;
use crate::{DEV_ID, DLL, EXE, LOCAL_ID, OPENCODE_SCHEME, Product, STABLE_ID};

mod electron;
mod location;

pub use location::InstallLocation;
pub use ru::folders::{documents, downloads, local_app_data, protected_folders, roaming_app_data};
use ru::scheme::same_path;
pub use ru::{
    Identity, LEGACY_READY_GRACE, RECEIPT, ReadyOwner, ReadySweepContext, StageReceipt,
    clear_stage_receipt, close_running, file_sha256, is_superseded_version, parse_ready_owner,
    process_gone, raw_command_line, read_stage_receipt, remove_dir, running_under,
    should_retire_legacy_staged, should_retire_ready, stage_receipt_path, strip_prefix_ci,
    write_stage_receipt,
};
pub use tx_win::is_dir_hold_error;

fn default_receipt_spec() -> ru::ProductSpec {
    Product::from_build(
        option_env!("OPENCODE_RUNE_WINDOW_TITLE"),
        option_env!("OPENCODE_RUNE_BUNDLE_ID"),
        option_env!("OPENCODE_RUNE_BUILD_CHANNEL"),
        option_env!("OPENCODE_RUNE_URL_SCHEME"),
        "",
    )
    .to_spec()
}

pub fn bundle_version(dir: &Path) -> Option<String> {
    ru::bundle_version(dir, EXE, Some(DLL))
}

/// Acquires the exclusive sibling install lock (`.{root_name}.install.lock`) shared with
/// `rune-update` so standalone setup swaps cannot race with an in-app update supervisor.
pub fn acquire_install_lock(root: &Path, blocking: bool) -> Result<InstallLock, String> {
    InstallLock::acquire(root, blocking).map_err(|e| e.to_string())
}

/// Replaces the contents of `root` in place from `staged` (evacuating the prior bundle to `old`)
/// when an external directory handle prevents renaming `root` itself.
///
/// Retries brief sharing/lock holds while `root` remains intact or cleanly rolled back, and runs
/// Win32 holder diagnostics once on final failure. Returns `Err((diagnostic, restored))` where
/// `restored` is `false` only when rollback could not restore `root` (meaning `old` must be kept).
pub fn replace_root_dir(
    root: &Path,
    staged: &Path,
    old: &Path,
    exe_name: &str,
    companion_dll: Option<&str>,
) -> Result<(), (String, bool)> {
    const RETRY_TRIES: usize = 20;
    let mut attempt = 0;
    loop {
        match tx_win::publish_inplace(root, staged, old, Some(exe_name), companion_dll) {
            Ok(()) => return Ok(()),
            Err((err, status)) => {
                let restored = !matches!(status, PublishFailure::Unrestored);
                attempt += 1;
                if restored && attempt < RETRY_TRIES && tx_win::is_dir_hold_error(&err.io) {
                    std::thread::sleep(Duration::from_millis(250));
                    continue;
                }
                let diag = tx_win::format_publish_error(
                    err.phase,
                    &err.path,
                    root,
                    exe_name,
                    companion_dll,
                    &err.io,
                );
                return Err((diag, restored));
            }
        }
    }
}

pub fn write_receipt(root: &Path) -> Result<(), String> {
    ru::write_receipt(&default_receipt_spec(), root)
}

pub fn has_receipt(root: &Path) -> bool {
    ru::has_receipt(&default_receipt_spec(), root)
}

pub fn installed_by_setup(root: &Path) -> bool {
    ru::installed_by_setup(&default_receipt_spec(), root)
}

pub fn default_root(p: &Product) -> Option<PathBuf> {
    ru::default_root(&p.to_spec())
}

pub fn other_installs(p: &Product) -> Vec<String> {
    let Ok(key) = CURRENT_USER.open(ru::UNINSTALL_KEY) else {
        return Vec::new();
    };
    let Ok(names) = key.keys() else {
        return Vec::new();
    };
    names
        .filter(|name| name != p.id() && in_opencode_family(name))
        .collect()
}

pub(super) fn in_opencode_family(name: &str) -> bool {
    name == STABLE_ID
        || name
            .strip_prefix("ai.opencode.desktop.")
            .is_some_and(|rest| !rest.is_empty())
        || name
            .strip_prefix(LEGACY_RUNE_ID)
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('.'))
}

pub(super) fn entry_at(root: &Path) -> bool {
    let Ok(key) = CURRENT_USER.open(ru::UNINSTALL_KEY) else {
        return false;
    };
    let Ok(names) = key.keys() else {
        return false;
    };
    names.filter(|name| in_opencode_family(name)).any(|name| {
        key.open(&name)
            .and_then(|entry| entry.get_string("InstallLocation"))
            .is_ok_and(|location| same_path(Path::new(&location), root))
    })
}

pub fn installed_root(p: &Product) -> Option<PathBuf> {
    ru::registry::entry_root(p.id())
}

pub fn registered_product_for_root(p: &Product, root: &Path) -> Option<Product> {
    if installed_root(p)
        .as_deref()
        .is_some_and(|r| same_path(r, root))
    {
        return Some(p.clone());
    }
    if p.id() == DEV_ID
        && ru::registry::entry_root(LEGACY_RUNE_ID)
            .as_deref()
            .is_some_and(|r| same_path(r, root))
    {
        return Some(legacy_rune_product(p.version()));
    }
    None
}

fn legacy_rune_product(version: &str) -> Product {
    Product::from_build(
        Some("OpenCode (Rune)"),
        Some(LEGACY_RUNE_ID),
        Some("dev"),
        Some("opencode-rune"),
        version,
    )
}

fn hand_back_legacy_scheme(p: &Product) -> Option<String> {
    if p.scheme().eq_ignore_ascii_case(OPENCODE_SCHEME) {
        return None;
    }
    hand_back_opencode()
}

pub fn register(p: &Product, root: &Path, desktop_shortcut: bool) -> Result<Vec<String>, String> {
    let spec = p.to_spec();
    ru::register(&spec, root, desktop_shortcut)?;
    let done: Vec<String> = hand_back_legacy_scheme(p).into_iter().collect();
    if !done.is_empty() {
        ru::folders::associations_changed();
    }
    Ok(done)
}

enum RefreshOwner {
    RegisteredHere,
    AdoptLegacyRune,
    CoexistWithLegacyRune,
    Unregistered,
}

fn classify_refresh_owner(p: &Product, root: &Path) -> RefreshOwner {
    let dev_root = installed_root(p);
    if dev_root.as_deref().is_some_and(|r| same_path(r, root)) {
        return RefreshOwner::RegisteredHere;
    }
    if p.id() == DEV_ID
        && ru::registry::entry_root(LEGACY_RUNE_ID).is_some_and(|r| same_path(&r, root))
    {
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

pub(super) fn retire_legacy_rune(p: &Product, root: &Path) -> Vec<String> {
    let mut done = Vec::new();
    let legacy = legacy_rune_product("");
    let exe = root.join(EXE);
    if exe.is_file()
        && let Some(dir) = ru::folders::taskbar_pins()
        && let Ok(entries) = std::fs::read_dir(&dir)
    {
        let clsid = p.toast_activator();
        let workdir = ru::folders::profile().unwrap_or_else(|| root.to_path_buf());
        for entry in entries.flatten() {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
                && ru::shortcut::target_of(&path).is_some_and(|t| same_path(&t, &exe))
                && let Err(e) = ru::shortcut::create(
                    &path,
                    &exe,
                    p.id(),
                    Some(clsid.as_str()),
                    p.name(),
                    &workdir,
                )
            {
                done.push(format!("legacy migration warning: {e}"));
            }
        }
    }
    done.extend(ru::unregister(&legacy.to_spec(), root));
    done
}

fn refresh_registered(p: &Product, root: &Path) -> Result<Vec<String>, String> {
    let refreshed = ru::refresh(&p.to_spec(), root)?;
    let done: Vec<String> = if refreshed {
        hand_back_legacy_scheme(p).into_iter().collect()
    } else {
        Vec::new()
    };
    if !done.is_empty() {
        ru::folders::associations_changed();
    }
    Ok(done)
}

pub fn refresh(p: &Product, root: &Path) -> Result<Vec<String>, String> {
    match classify_refresh_owner(p, root) {
        RefreshOwner::RegisteredHere => refresh_registered(p, root),
        RefreshOwner::AdoptLegacyRune => {
            let exe = root.join(EXE);
            let legacy = legacy_rune_product(p.version());
            let had_desktop_link = ru::folders::desktop()
                .map(|dir| dir.join(link_name(&legacy)))
                .is_some_and(|link| {
                    ru::shortcut::target_of(&link).is_some_and(|t| same_path(&t, &exe))
                });
            let mut done = register(p, root, had_desktop_link)?;
            done.extend(retire_legacy_rune(p, root));
            Ok(done)
        }
        RefreshOwner::CoexistWithLegacyRune => {
            refresh_registered(&legacy_rune_product(p.version()), root)
        }
        RefreshOwner::Unregistered => Ok(Vec::new()),
    }
}

pub fn settle_identity(p: &Product, root: &Path) -> Identity {
    ru::settle_identity(&p.to_spec(), root)
}

pub fn repair_scheme(p: &Product, root: &Path) -> Option<String> {
    ru::repair_scheme(&p.to_spec(), root)
}

pub fn unregister(p: &Product, root: &Path) -> Vec<String> {
    let mut done = ru::unregister(&p.to_spec(), root);
    let scheme_path = format!(r"Software\Classes\{}", p.scheme());
    if p.scheme().eq_ignore_ascii_case(OPENCODE_SCHEME)
        && done.iter().any(|line| line.contains(&scheme_path))
    {
        done.extend(restore_opencode_if_missing());
    }
    done.extend(hand_back_legacy_scheme(p));
    ru::folders::associations_changed();
    done
}

pub(super) fn link_name(p: &Product) -> String {
    if p.id() == LOCAL_ID {
        format!("{} (Local).lnk", p.name())
    } else {
        format!("{}.lnk", p.name())
    }
}

fn live_registered_exe(id: &str) -> Option<PathBuf> {
    ru::registry::entry_root(id)
        .filter(|root| root.is_absolute())
        .map(|root| root.join(EXE))
        .filter(|exe| exe.is_file())
}

fn write_opencode_fallback() -> Option<(PathBuf, bool)> {
    let path = format!(r"Software\Classes\{OPENCODE_SCHEME}");
    if let Some(exe) = live_registered_exe(STABLE_ID) {
        let ok =
            ru::registry::write_scheme(OPENCODE_SCHEME, crate::default_name(Some("stable")), &exe)
                .is_ok();
        return Some((exe, ok));
    }
    if let Some(exe) = live_registered_exe(DEV_ID) {
        let ok =
            ru::registry::write_scheme(OPENCODE_SCHEME, crate::default_name(Some("dev")), &exe)
                .is_ok();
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

fn restore_opencode_if_missing() -> Option<String> {
    if ru::registry::scheme_command(OPENCODE_SCHEME).is_some() {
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

fn hand_back_opencode() -> Option<String> {
    let path = format!(r"Software\Classes\{OPENCODE_SCHEME}");
    let command = CURRENT_USER
        .open(format!(r"{path}\shell\open\command"))
        .ok()?
        .get_string("")
        .ok()?;
    let program = PathBuf::from(
        command
            .trim_start()
            .trim_start_matches('"')
            .split('"')
            .next()
            .unwrap_or_default()
            .trim(),
    );
    let ours = program
        .file_name()
        .is_some_and(|n| n.to_string_lossy().eq_ignore_ascii_case(EXE));
    let stable_exe = live_registered_exe(STABLE_ID);
    let dev_exe = live_registered_exe(DEV_ID);
    if program.is_file() {
        if !ours {
            return None;
        }
        if stable_exe
            .as_deref()
            .is_some_and(|exe| same_path(&program, exe))
            || dev_exe
                .as_deref()
                .is_some_and(|exe| same_path(&program, exe))
        {
            return None;
        }
    }
    CURRENT_USER.remove_tree(&path).ok()?;
    let Some((target, written)) = write_opencode_fallback() else {
        return Some(format!(
            "removed HKCU\\{path} (it started {})",
            program.display()
        ));
    };
    Some(if written {
        format!(
            "handed HKCU\\{path} back to {} (it started {})",
            target.display(),
            program.display()
        )
    } else {
        format!(
            "removed HKCU\\{path}; couldn't point it at {}",
            target.display()
        )
    })
}

fn opencode_desktop() -> Option<PathBuf> {
    let uninstall = CURRENT_USER.open(ru::UNINSTALL_KEY).ok()?;
    let rank = |exe: &Path| {
        let name = exe.file_name()?.to_str()?;
        ["opencode.exe", "opencode beta.exe", "opencode dev.exe"]
            .iter()
            .position(|known| name.eq_ignore_ascii_case(known))
    };
    uninstall
        .keys()
        .ok()?
        .filter_map(|name| uninstall.open(&name).ok()?.get_string("DisplayIcon").ok())
        .map(|icon| {
            PathBuf::from(
                icon.trim()
                    .trim_matches('"')
                    .rsplit_once(',')
                    .map_or(icon.trim(), |(path, _)| path)
                    .trim_matches('"'),
            )
        })
        .filter(|exe| exe.is_file())
        .filter_map(|exe| Some((rank(&exe)?, exe)))
        .min_by_key(|(rank, _)| *rank)
        .map(|(_, exe)| exe)
}
