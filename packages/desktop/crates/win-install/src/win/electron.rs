//! Migrate per-user Electron installs (`OpenCode` and `OpenCode Dev`) from
//! `packages/desktop/resources/windows/installer.nsh`.

use std::{
    fs, io,
    os::windows::fs::MetadataExt as _,
    path::{Path, PathBuf},
    time::Duration,
};

use ru::scheme::same_path;
use rune_update::win_install as ru;
use windows::Win32::Foundation::{ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND};
use windows::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
use windows::core::HRESULT;
use windows_registry::CURRENT_USER;

use super::link_name;
use crate::{DEV_ID, Product, STABLE_ID};

const SHARED: &str = "@opencodedesktop";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ChannelSpec {
    pub app_id: &'static str,
    pub exe: &'static str,
    pub uninstaller: &'static str,
    pub guid: &'static str,
}

pub(super) const CHANNELS: &[ChannelSpec] = &[
    ChannelSpec {
        app_id: STABLE_ID,
        exe: "OpenCode.exe",
        uninstaller: "Uninstall OpenCode.exe",
        guid: "d074f30d-5f88-5885-b075-be1348cc7676",
    },
    ChannelSpec {
        app_id: DEV_ID,
        exe: "OpenCode Dev.exe",
        uninstaller: "Uninstall OpenCode Dev.exe",
        guid: "b82a3793-6cb8-5d2a-9ed8-4e6f2297ac4b",
    },
];

impl ChannelSpec {
    pub(super) fn for_id(id: &str) -> Option<Self> {
        CHANNELS.iter().copied().find(|spec| spec.app_id == id)
    }
}

pub(super) fn is_shared(path: &Path) -> bool {
    path.file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(SHARED))
}

fn is_regular_dir(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
}

fn shared_dir() -> Option<PathBuf> {
    Some(ru::folders::user_programs()?.join(SHARED))
}

fn uninstall_key(id: &str) -> String {
    format!(r"{}\{id}", ru::UNINSTALL_KEY)
}

fn location(key: &str, value: &str) -> Option<String> {
    CURRENT_USER.open(key).ok()?.get_string(value).ok()
}

pub(super) fn find_electron_root(
    spec: ChannelSpec,
    default: Option<&Path>,
    explicit: Option<&Path>,
) -> Option<PathBuf> {
    let uninstall = uninstall_key(spec.guid);
    let from_icon = || {
        let icon = location(&uninstall, "DisplayIcon")?;
        let path = icon.trim().trim_end_matches(",0").trim().trim_matches('"');
        Some(Path::new(path).parent()?.to_owned())
    };
    let folder = |s: String| PathBuf::from(s.trim().trim_matches('"'));
    [
        location(&format!(r"Software\{}", spec.guid), "InstallLocation").map(folder),
        location(&uninstall, "InstallLocation").map(folder),
        from_icon(),
    ]
    .into_iter()
    .flatten()
    .find(|root| {
        root.is_absolute()
            && (root.join(spec.exe).is_file()
                || (root.join(crate::EXE).is_file()
                    && super::has_receipt(root)
                    && !super::entry_at(root)))
    })
    .or_else(|| {
        let shared = shared_dir().filter(|dir| is_regular_dir(dir));
        [explicit, default, shared.as_deref()]
            .into_iter()
            .flatten()
            .find(|root| root.join(spec.exe).is_file())
            .map(Path::to_owned)
    })
}

fn retarget_links(
    spec: ChannelSpec,
    p: &Product,
    root: &Path,
    old: Option<&Path>,
    desktop_written: bool,
    warn: &dyn Fn(&str),
) {
    let new_exe = root.join(crate::EXE);
    let replaced = root.join(spec.exe);
    let old = old.map(|dir| dir.join(spec.exe));
    let clsid = p.toast_activator();
    let workdir = ru::folders::profile().unwrap_or_else(|| root.to_owned());
    let retarget = |link: &Path, desktop| {
        if ru::shortcut::target_of(link).is_some_and(|t| {
            same_path(&t, &replaced)
                || old.as_ref().is_some_and(|exe| same_path(&t, exe))
                || (desktop && same_path(&t, &new_exe))
        }) {
            ru::shortcut::create(
                link,
                &new_exe,
                p.id(),
                Some(clsid.as_str()),
                p.name(),
                &workdir,
            )?;
        }
        Ok::<(), String>(())
    };
    if !desktop_written
        && let Some(dir) = ru::folders::desktop()
        && let Err(e) = retarget(&dir.join(link_name(p)), true)
    {
        warn(&e);
    }
    if let Some(dir) = ru::folders::taskbar_pins() {
        visit_entries(&dir, warn, &|entry| {
            let path = entry.path();
            if path
                .extension()
                .is_some_and(|ext| ext.eq_ignore_ascii_case("lnk"))
            {
                retarget(&path, false)?;
            }
            Ok(())
        });
    }
}

#[allow(unsafe_code)]
fn shortcut_app_id(path: &Path) -> Option<String> {
    use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
    use windows::Win32::System::Com::StructuredStorage::PropVariantClear;
    use windows::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx,
        IPersistFile, STGM_READ,
    };
    use windows::Win32::System::Variant::VT_LPWSTR;
    use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
    use windows::Win32::UI::Shell::{IShellLinkW, ShellLink};
    use windows::core::{HSTRING, Interface as _};

    if !path.is_file() {
        return None;
    }
    // SAFETY: COM calls on a freshly created `IShellLinkW`; the returned `PROPVARIANT` is always
    // released with `PropVariantClear` before returning.
    unsafe {
        let _ = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).ok()?;
        let file: IPersistFile = link.cast().ok()?;
        file.Load(&HSTRING::from(path.as_os_str()), STGM_READ)
            .ok()?;
        let store: IPropertyStore = link.cast().ok()?;
        let mut value = store.GetValue(&PKEY_AppUserModel_ID).ok()?;
        let inner = &value.Anonymous.Anonymous;
        let id = if inner.vt == VT_LPWSTR && !inner.Anonymous.pwszVal.is_null() {
            inner.Anonymous.pwszVal.to_string().ok()
        } else {
            None
        };
        let _ = PropVariantClear(&raw mut value);
        id
    }
}

fn remove_colliding_electron_shortcut(p: &Product, root: &Path, warn: &dyn Fn(&str)) {
    let Some(link) = ru::folders::programs().map(|dir| dir.join("Electron.lnk")) else {
        return;
    };
    if !link.is_file() {
        return;
    }
    if !shortcut_app_id(&link).is_some_and(|id| id.eq_ignore_ascii_case(p.id())) {
        return;
    }
    let new_exe = root.join(crate::EXE);
    if ru::shortcut::target_of(&link).is_some_and(|t| same_path(&t, &new_exe)) {
        return;
    }
    if let Err(e) = fs::remove_file(&link)
        && e.kind() != io::ErrorKind::NotFound
    {
        warn(&format!(
            "couldn't remove colliding {}: {e}",
            link.display()
        ));
    }
}

fn entries_if_present(
    dir: &Path,
) -> Result<impl Iterator<Item = io::Result<fs::DirEntry>>, String> {
    let entries = match fs::read_dir(dir) {
        Ok(entries) => Some(entries),
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(e) => return Err(format!("couldn't read {}: {e}", dir.display())),
    };
    Ok(entries.into_iter().flatten())
}

fn visit_entries(
    dir: &Path,
    warn: &dyn Fn(&str),
    visit: &dyn Fn(fs::DirEntry) -> Result<(), String>,
) {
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

fn leave_shared(spec: ChannelSpec, pspec: &ru::ProductSpec, dir: &Path) -> Result<(), String> {
    if !same_path(&ru::checked_path_for(pspec, dir)?, dir) {
        return Err(format!(
            "the shared install directory changed: {}",
            dir.display()
        ));
    }
    let mut removed_channel_file = false;
    let mut errors = Vec::new();
    for name in [spec.uninstaller, spec.exe] {
        let file = dir.join(name);
        match fs::remove_file(&file) {
            Ok(()) => removed_channel_file = true,
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("couldn't remove {}: {e}", file.display())),
        }
    }
    if !errors.is_empty() {
        return Err(errors.join("; "));
    }
    for entry in entries_if_present(dir)? {
        let name = entry
            .map_err(|e| e.to_string())?
            .file_name()
            .to_string_lossy()
            .to_ascii_lowercase();
        if name == "opencode.exe"
            || (name.ends_with(".exe")
                && (name.starts_with("opencode ") || name.starts_with("uninstall ")))
        {
            return Ok(());
        }
    }
    let retire = if removed_channel_file {
        fs::remove_dir_all(dir)
    } else {
        fs::remove_dir(dir)
    };
    match retire {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) if !removed_channel_file && e.kind() == io::ErrorKind::DirectoryNotEmpty => Ok(()),
        Err(e) => Err(format!("couldn't retire {}: {e}", dir.display())),
    }
}

fn leftover_shared(spec: ChannelSpec, pspec: &ru::ProductSpec) -> Option<PathBuf> {
    let dir = shared_dir().filter(|dir| is_regular_dir(dir))?;
    let needs_cleanup = dir.join(spec.exe).is_file()
        || dir.join(spec.uninstaller).is_file()
        || entries_if_present(&dir)
            .ok()
            .is_some_and(|mut entries| entries.next().is_none());
    if !needs_cleanup {
        return None;
    }
    ru::checked_path_for(pspec, &dir)
        .ok()
        .filter(|dir| is_shared(dir))
}

fn remove_stages(pspec: &ru::ProductSpec, root: &Path, warn: &dyn Fn(&str)) {
    let Some((parent, name)) = root.parent().zip(root.file_name()) else {
        return;
    };
    let name = name.to_string_lossy().to_lowercase();
    let (staging, update) = (format!("{name}.staging"), format!("{name}.update-"));
    visit_entries(parent, warn, &|entry| {
        let name = entry.file_name().to_string_lossy().to_lowercase();
        if (name == staging || name.starts_with(&update))
            && entry.file_type().map_err(|e| e.to_string())?.is_dir()
        {
            let path = entry.path();
            if same_path(&ru::checked_path_for(pspec, &path)?, &path) && !ru::remove_dir(&path) {
                return Err(format!("couldn't remove {}", path.display()));
            }
        }
        Ok(())
    });
}

pub(super) fn finish(
    spec: ChannelSpec,
    p: &Product,
    root: &Path,
    old: Option<&Path>,
    desktop_written: bool,
    log: &dyn Fn(&str),
) -> Result<(), String> {
    for key in [uninstall_key(spec.guid), format!(r"Software\{}", spec.guid)] {
        if let Err(e) = CURRENT_USER.remove_tree(&key)
            && ![ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND]
                .iter()
                .any(|code| e.code() == HRESULT::from_win32(code.0))
        {
            return Err(format!("couldn't remove HKCU\\{key}: {e}"));
        }
    }
    let pspec = p.to_spec();
    let warn = |why: &str| log(&format!("Electron migration warning: {why}"));
    retarget_links(spec, p, root, old, desktop_written, &warn);
    remove_colliding_electron_shortcut(p, root, &warn);
    if root
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(spec.app_id))
        || old.is_some_and(|old| same_path(old, root))
    {
        remove_stages(&pspec, root, &warn);
    }
    let shared = old
        .filter(|dir| is_shared(dir))
        .map(Path::to_owned)
        .or_else(|| leftover_shared(spec, &pspec));
    if let Some(shared) = shared
        && let Err(e) = leave_shared(spec, &pspec, &shared)
    {
        warn(&e);
    }
    ru::folders::associations_changed();
    Ok(())
}

pub(super) fn running_for_install(root: &Path, old_exe: Option<&Path>) -> Vec<u32> {
    ru::process::running_for_install(root, old_exe)
}

pub(super) fn close_for_install(
    root: &Path,
    old_exe: Option<&Path>,
    grace: Duration,
    send_wm_close: bool,
) -> bool {
    ru::process::close_for_install(root, old_exe, grace, send_wm_close)
}
