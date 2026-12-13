//! Copies of the app running from an install, which the setup and the uninstaller close before
//! they replace or remove its files (Windows locks a running program's files).
// Process walks and window messages are Win32; each block says what it relies on.
#![allow(unsafe_code)]

use std::path::Path;
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_TERMINATE, QueryFullProcessImageNameW,
    TerminateProcess,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};
use windows::core::{BOOL, PWSTR};

use super::scheme::same_path;

/// GetCommandLineW is in the Environment feature of windows-rs. Use its one kernel32 import
/// here so reading NSIS's unquoted /D= tail doesn't add a feature to every win-install client.
pub fn raw_command_line() -> Option<String> {
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetCommandLineW() -> windows::core::PCWSTR;
    }
    // SAFETY: Windows owns the NUL-terminated command line for this process's lifetime. Copy it.
    unsafe { GetCommandLineW().to_string().ok() }
}

/// Hash an open bundle file with Windows CNG. The caller reuses the buffer for the whole tree.
/// The archive's expected SHA-256 digests are inside the signed setup, not in the stage.
pub fn file_sha256(file: &mut std::fs::File, buffer: &mut [u8; 64 * 1024]) -> std::io::Result<[u8; 32]> {
    use std::ffi::c_void;
    use std::io::{self, Read as _};
    use std::ptr;

    type Handle = *mut c_void;
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptCreateHash(algorithm: Handle, hash: *mut Handle, object: *mut u8, size: u32, secret: *const u8, len: u32, flags: u32) -> i32;
        fn BCryptHashData(hash: Handle, data: *const u8, len: u32, flags: u32) -> i32;
        fn BCryptFinishHash(hash: Handle, digest: *mut u8, len: u32, flags: u32) -> i32;
        fn BCryptDestroyHash(hash: Handle) -> i32;
    }
    struct Hash(Handle);
    impl Drop for Hash {
        fn drop(&mut self) {
            // SAFETY: this wrapper owns one successfully created CNG hash handle.
            unsafe { BCryptDestroyHash(self.0) };
        }
    }
    fn check(status: i32) -> io::Result<()> {
        if status >= 0 {
            Ok(())
        } else {
            Err(io::Error::other(format!("CNG SHA-256: {status:#x}")))
        }
    }
    // BCRYPT_SHA256_ALG_HANDLE is the documented Windows 10+ pseudo-handle (bcrypt.h).
    let mut raw: Handle = ptr::null_mut();
    // SAFETY: CNG allocates the hash object and writes our handle. SHA-256 takes no secret.
    check(unsafe { BCryptCreateHash(ptr::without_provenance_mut(0x41), &raw mut raw, ptr::null_mut(), 0, ptr::null(), 0, 0) })?;
    let hash = Hash(raw);
    loop {
        let len = file.read(buffer)?;
        if len == 0 {
            break;
        }
        // SAFETY: len is at most the buffer size, and hash is live throughout the call.
        check(unsafe { BCryptHashData(hash.0, buffer.as_ptr(), len as u32, 0) })?;
    }
    let mut digest = [0; 32];
    // SAFETY: digest has SHA-256's exact output size.
    check(unsafe { BCryptFinishHash(hash.0, digest.as_mut_ptr(), 32, 0) })?;
    Ok(digest)
}

/// Every other process whose program lives under `root`.
pub fn running_under(root: &Path) -> Vec<u32> {
    running_for_install(root, None)
}

/// When a stable install leaves the shared Electron folder, include just its exact image there.
pub(super) fn running_for_install(root: &Path, old_exe: Option<&Path>) -> Vec<u32> {
    running_images(&image_filter(root, old_exe))
}

fn image_filter<'a>(root: &Path, old_exe: Option<&'a Path>) -> impl Fn(&str) -> bool + use<'a> {
    let prefix = format!("{}\\", root.to_string_lossy().trim_end_matches('\\').to_lowercase());
    move |path| starts_with_folded(path, &prefix) || old_exe.is_some_and(|exe| same_path(Path::new(path), exe))
}

fn running_images(matches: &dyn Fn(&str) -> bool) -> Vec<u32> {
    // SAFETY: GetCurrentProcessId has no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    let mut found = Vec::new();
    // SAFETY: walks a snapshot this function owns and closes; each entry is read into `entry`,
    // whose size field is set as the API asks.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            if pid != me && image(pid).as_deref().is_some_and(matches) {
                found.push(pid);
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        _ = CloseHandle(snap);
    }
    found
}

/// `path.to_lowercase().starts_with(lower_prefix)`, without the allocation when `path` is ASCII
/// (its Unicode lowercase is then its ASCII lowercase, byte for byte).
fn starts_with_folded(path: &str, lower_prefix: &str) -> bool {
    if !path.is_ascii() {
        return path.to_lowercase().starts_with(lower_prefix);
    }
    path.as_bytes().get(..lower_prefix.len()).is_some_and(|head| head.eq_ignore_ascii_case(lower_prefix.as_bytes()))
}

fn image(pid: u32) -> Option<String> {
    // SAFETY: a query-only handle, closed once; the buffer outlives the call.
    unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let name = image_name(process);
        _ = CloseHandle(process);
        name
    }
}

fn image_name(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: the caller holds this query handle and the buffer outlives the call.
    unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.ok()?;
    Some(String::from_utf16_lossy(&buf[..len as usize]))
}

/// Asks every copy running from `root` to close, as its close button would (so it saves its
/// windows), and ends those still running after `grace`. True once none runs.
pub fn close_running(root: &Path, grace: Duration) -> bool {
    close_for_install(root, None, grace, true)
}

pub(super) fn close_for_install(root: &Path, old_exe: Option<&Path>, grace: Duration, send_wm_close: bool) -> bool {
    let matches = image_filter(root, old_exe);
    let running = || running_images(&matches);
    let pids = running();
    if pids.is_empty() {
        return true;
    }
    // NsisUpdater starts setup just before app.quit(). Let Electron run its own quit handler
    // on an update, as packages/desktop/resources/windows/installer.nsh does.
    if send_wm_close {
        for hwnd in windows_of(&pids) {
            // SAFETY: posts a message to a window; a window that went meanwhile just fails the call.
            _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
        }
    }
    if wait_for_exit(&running, grace) {
        return true;
    }
    for pid in running() {
        // SAFETY: a query/terminate handle, closed once. Recheck the image on this handle:
        // a PID from the snapshot may already have been reused by a different channel.
        unsafe {
            if let Ok(process) = OpenProcess(PROCESS_TERMINATE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) {
                if image_name(process).as_deref().is_some_and(&matches) {
                    _ = TerminateProcess(process, 1);
                }
                _ = CloseHandle(process);
            }
        }
    }
    wait_for_exit(&running, Duration::from_millis(500))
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

/// The visible top-level windows of `pids` that no other window owns.
fn windows_of(pids: &[u32]) -> Vec<HWND> {
    struct Walk<'a> {
        pids: &'a [u32],
        found: Vec<HWND>,
    }
    unsafe extern "system" fn each(hwnd: HWND, walk: LPARAM) -> BOOL {
        // SAFETY: `walk` points at the `Walk` `windows_of` passed, alive for the enumeration.
        unsafe {
            let walk = &mut *(walk.0 as *mut Walk);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if walk.pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() && !owned {
                walk.found.push(hwnd);
            }
            BOOL(1)
        }
    }
    let mut walk = Walk { pids, found: Vec::new() };
    // SAFETY: the callback only touches `walk`, which outlives the enumeration.
    _ = unsafe { EnumWindows(Some(each), LPARAM(&mut walk as *mut Walk as isize)) };
    walk.found
}
