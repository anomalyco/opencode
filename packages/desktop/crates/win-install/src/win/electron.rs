//! Migrate per-user Electron installs (`OpenCode` and `OpenCode Dev`) from
//! `packages/desktop/resources/windows/installer.nsh`.

use std::{
    fs, io,
    os::windows::fs::MetadataExt as _,
    path::{Path, PathBuf},
    time::{Duration, Instant},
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

// TODO(D-RW): delegate `running_for_install` / `close_for_install` directly to
// `rune_update::win_install::process::{running_for_install, close_for_install}` once `PR D-RW`
// makes them `pub`.
#[allow(unsafe_code)]
pub(super) fn running_for_install(root: &Path, old_exe: Option<&Path>) -> Vec<u32> {
    if old_exe.is_none() {
        return ru::running_under(root);
    }
    running_images(&image_filter(root, old_exe))
}

#[allow(unsafe_code)]
pub(super) fn close_for_install(
    root: &Path,
    old_exe: Option<&Path>,
    grace: Duration,
    send_wm_close: bool,
) -> bool {
    if old_exe.is_none() && send_wm_close {
        return ru::close_running(root, grace);
    }
    use windows::Win32::Foundation::{CloseHandle, LPARAM, WPARAM};
    use windows::Win32::System::Threading::{
        OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, TerminateProcess,
    };
    use windows::Win32::UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE};

    let matches = image_filter(root, old_exe);
    let running = || running_images(&matches);
    let pids = running();
    if pids.is_empty() {
        return true;
    }
    if send_wm_close {
        for hwnd in windows_of(&pids) {
            // SAFETY: best-effort `WM_CLOSE` to an enumerated top-level window.
            let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
    if wait_for_exit(&running, grace) {
        return true;
    }
    for pid in running() {
        // SAFETY: query/terminate handle rechecks the image name before terminating and closes once.
        unsafe {
            if let Ok(process) = OpenProcess(
                PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION,
                false,
                pid,
            ) {
                if image_name(process).as_deref().is_some_and(&matches) {
                    let _ = TerminateProcess(process, 1);
                }
                let _ = CloseHandle(process);
            }
        }
    }
    wait_for_exit(&running, Duration::from_millis(500))
}

fn image_filter<'a>(root: &Path, old_exe: Option<&'a Path>) -> impl Fn(&str) -> bool + use<'a> {
    let prefix = format!(
        "{}\\",
        root.to_string_lossy().trim_end_matches('\\').to_lowercase()
    );
    move |path| {
        let under = if path.is_ascii() {
            path.as_bytes()
                .get(..prefix.len())
                .is_some_and(|head| head.eq_ignore_ascii_case(prefix.as_bytes()))
        } else {
            path.to_lowercase().starts_with(&prefix)
        };
        under || old_exe.is_some_and(|exe| same_path(Path::new(path), exe))
    }
}

#[allow(unsafe_code)]
fn running_images(matches: &dyn Fn(&str) -> bool) -> Vec<u32> {
    use windows::Win32::Foundation::CloseHandle;
    use windows::Win32::System::Diagnostics::ToolHelp::{
        CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW,
        TH32CS_SNAPPROCESS,
    };
    use windows::Win32::System::Threading::{
        GetCurrentProcessId, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION,
    };

    // SAFETY: `GetCurrentProcessId` has no preconditions; snapshot and process handles are closed locally.
    unsafe {
        let me = GetCurrentProcessId();
        let mut found = Vec::new();
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else {
            return found;
        };
        let mut entry = PROCESSENTRY32W {
            dwSize: size_of::<PROCESSENTRY32W>() as u32,
            ..Default::default()
        };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            if pid != me
                && let Ok(proc_h) = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid)
            {
                let hit = image_name(proc_h).as_deref().is_some_and(matches);
                let _ = CloseHandle(proc_h);
                if hit {
                    found.push(pid);
                }
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
        found
    }
}

#[allow(unsafe_code)]
fn image_name(process: windows::Win32::Foundation::HANDLE) -> Option<String> {
    use windows::Win32::System::Threading::{PROCESS_NAME_WIN32, QueryFullProcessImageNameW};
    use windows::core::PWSTR;

    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: caller owns `process` and `buf` outlives the query.
    unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_WIN32,
            PWSTR(buf.as_mut_ptr()),
            &mut len,
        )
    }
    .ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

fn wait_for_exit(running: &dyn Fn() -> Vec<u32>, grace: Duration) -> bool {
    let deadline = Instant::now() + grace;
    loop {
        if running().is_empty() {
            return true;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return false;
        }
        std::thread::sleep(remaining.min(Duration::from_millis(50)));
    }
}

#[allow(unsafe_code)]
fn windows_of(pids: &[u32]) -> Vec<windows::Win32::Foundation::HWND> {
    use windows::Win32::Foundation::{HWND, LPARAM};
    use windows::Win32::UI::WindowsAndMessaging::{
        EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible,
    };
    use windows::core::BOOL;

    struct Walk<'a> {
        pids: &'a [u32],
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, walk: LPARAM) -> BOOL {
        // SAFETY: `walk` points at the live `Walk` passed by `windows_of`.
        unsafe {
            let w = &mut *(walk.0 as *mut Walk<'_>);
            let mut pid = 0u32;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if w.pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() && !owned {
                w.found.push(hwnd);
            }
            BOOL(1)
        }
    }
    let mut walk = Walk {
        pids,
        found: Vec::new(),
    };
    // SAFETY: `walk` lives through the synchronous `EnumWindows` call.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&raw mut walk as isize)) };
    walk.found
}
