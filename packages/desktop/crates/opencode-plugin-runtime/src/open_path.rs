//! Opens a verified, non-executable local file or folder with the OS default application
//! (`System:OpenPath`), enforcing `browser_policy::verify_local_path`, executable/script/shortcut
//! blocking, CLSID blocking, headless no-op, off-UI-thread launch, and
//! `harness_log::record("openPath", ...)` so proof runs never launch desktop apps.

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

/// Dangerous shell-executable, installer, script, and shortcut extensions refused by `System:OpenPath`.
#[cfg(not(target_arch = "wasm32"))]
const BLOCKED_EXTENSIONS: &[&str] = &[
    "exe", "bat", "cmd", "com", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "lnk",
    "url", "msi", "msp", "scr", "scf", "pif", "reg", "command", "tool", "terminal", "webloc",
    "desktop", "cpl", "msc", "chm", "inf", "appref-ms", "settingcontent-ms", "library-ms",
    "search-ms", "jar", "msix", "appx", "msixbundle", "appxbundle", "inetloc", "fileloc", "scpt",
    "applescript", "mobileconfig",
];

/// Strips Windows' `\\?\` verbatim prefix ONLY for local drive paths (`\\?\C:\...`),
/// never for `\\?\UNC\...` or device namespace paths.
#[cfg(not(target_arch = "wasm32"))]
fn strip_local_drive_verbatim(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("\\\\?\\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
            return rest;
        }
    }
    raw
}

#[cfg(not(target_arch = "wasm32"))]
fn is_blocked_target(path: &Path, verified_str: &str, is_dir: bool) -> bool {
    if browser_policy::is_clsid_folder_name(verified_str) || browser_policy::is_macos_bundle(verified_str) {
        return true;
    }
    if !is_dir {
        if let Some(ext) = Path::new(verified_str).extension().and_then(|e| e.to_str())
            && BLOCKED_EXTENSIONS.iter().any(|b| ext.eq_ignore_ascii_case(b))
        {
            return true;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && BLOCKED_EXTENSIONS.iter().any(|b| ext.eq_ignore_ascii_case(b))
        {
            return true;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(meta) = std::fs::metadata(verified_str)
                && meta.is_file()
                && (meta.permissions().mode() & 0o111 != 0)
            {
                return true;
            }
        }
    }
    false
}

/// Validates and opens `abs_path` (already confined to an allowed root by the caller) with the OS
/// default application. Validation and harness recording happen synchronously; actual OS launch
/// runs off the UI thread so the 120 Hz loop never stalls.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_local_path(abs_path: &Path) -> bool {
    let Some(raw) = abs_path.to_str() else {
        return false;
    };
    let clean_raw = strip_local_drive_verbatim(raw);
    let Ok(verified) = browser_policy::verify_local_path(clean_raw) else {
        return false;
    };
    if is_blocked_target(abs_path, &verified.path, verified.is_dir) {
        return false;
    }
    if harness_log::record("openPath", &[("path", &verified.path)]) {
        return true;
    }
    if rune::is_headless() {
        return true;
    }
    let target = verified.path;
    rune::task::spawn("plugin-open-path", move || {
        let _ = launch(&target);
    })
    .is_ok()
}

#[cfg(target_arch = "wasm32")]
pub fn open_local_path(_abs_path: &std::path::Path) -> bool {
    false
}

#[cfg(windows)]
#[allow(unsafe_code)]
fn launch(clean: &str) -> bool {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::UI::Shell::{SEE_MASK_FLAG_NO_UI, SHELLEXECUTEINFOW, ShellExecuteExW};
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    let verb: Vec<u16> = OsStr::new("open").encode_wide().chain([0]).collect();
    let target: Vec<u16> = OsStr::new(clean).encode_wide().chain([0]).collect();
    // SAFETY: `SHELLEXECUTEINFOW` is a plain C struct safe to zero-initialize.
    let mut info: SHELLEXECUTEINFOW = unsafe { std::mem::zeroed() };
    info.cbSize = std::mem::size_of::<SHELLEXECUTEINFOW>() as u32;
    info.fMask = SEE_MASK_FLAG_NO_UI;
    info.lpVerb = verb.as_ptr();
    info.lpFile = target.as_ptr();
    info.nShow = SW_SHOWNORMAL;
    // SAFETY: `info` has exact `cbSize` and valid NUL-terminated UTF-16 `verb` and `target`
    // buffers alive across the synchronous `ShellExecuteExW` call.
    unsafe { ShellExecuteExW(&raw mut info) != 0 }
}

#[cfg(target_os = "macos")]
fn launch(clean: &str) -> bool {
    use std::process::{Command, Stdio};
    Command::new("/usr/bin/open")
        .arg("--")
        .arg(clean)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(target_os = "linux")]
fn launch(clean: &str) -> bool {
    use std::process::{Command, Stdio};
    Command::new("xdg-open")
        .arg(clean)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .is_ok()
}

#[cfg(not(any(windows, target_os = "macos", target_os = "linux", target_arch = "wasm32")))]
fn launch(_clean: &str) -> bool {
    false
}
