//! Unpacks the engine archive as it arrives via the shared `tar-zst` crate under
//! `Policy::strict_bundle`: zstd (at most an 8 MiB window) around a strict POSIX `ustar` archive
//! of plain files under `OpenCode Browser Engine/`. Any other entry (a link, a device, extended
//! headers, or an absolute / `..` / non-portable path) fails the install, so an archive can only
//! ever write inside the folder it unpacks into.

use std::io::Read;
use std::path::Path;

use crate::download::Cut;
use crate::installer::{ENGINE_BUNDLE_NAME, Fault, err_write};

/// Streaming copy buffer (1 MiB) so each unbuffered file write lands in a single large chunk.
const IO_BUF_BYTES: usize = 1 << 20;

pub(crate) enum UnpackError {
    /// It isn't an archive this unpacks, or the stream under it failed (the download's reader
    /// then knows why).
    Format,
    /// Writing a file failed.
    Write(Fault),
    /// The decoder or its buffer couldn't get memory (a computer out of commit): the bytes so far
    /// stay, and a retry goes on.
    Memory,
}

/// Unpacks `archive` into `dest` (a fresh staging directory owned by the caller), calling `unpacked` with each file's path once
/// it's whole and closed. Verifies trailing zero blocks and clean zstd frame termination.
pub(crate) fn tar_zst(archive: &mut dyn Read, dest: &Path, unpacked: &mut dyn FnMut(&Path)) -> Result<(), UnpackError> {
    #[cfg(feature = "faults")]
    fault::memory()?;
    let mut policy = tar_zst::Policy::strict_bundle(ENGINE_BUNDLE_NAME);
    policy.io_buf_bytes = IO_BUF_BYTES;
    #[cfg(feature = "faults")]
    let mut before_write = fault::write;
    let hooks = tar_zst::Hooks {
        on_file: Some(unpacked),
        #[cfg(feature = "faults")]
        before_write: Some(&mut before_write),
        #[cfg(not(feature = "faults"))]
        before_write: None,
    };
    tar_zst::unpack_reader_with(archive, dest, policy, hooks).map_err(|err| match err {
        tar_zst::Error::Format(_) => UnpackError::Format,
        tar_zst::Error::Write { source, .. } => UnpackError::Write(err_write(&source)),
        tar_zst::Error::Memory(_) => UnpackError::Memory,
    })
}

/// Harness builds only (the `faults` feature): `OPENCODE_BROWSER_FAULT_DISK_FULL=<n>` makes the
/// process's nth unpack write fail as a full disk does (ERROR_DISK_FULL, ENOSPC), once, so the
/// pane's disk-full case can be shown without filling a disk.
#[cfg(feature = "faults")]
mod fault {
    use std::sync::atomic::{AtomicU64, Ordering};

    static WRITES: AtomicU64 = AtomicU64::new(0);
    static MEMORY: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

    /// `OPENCODE_BROWSER_FAULT_NO_MEMORY=1`: the process's first unpack finds no memory for its
    /// buffer, as on a computer out of commit.
    pub(super) fn memory() -> Result<(), super::UnpackError> {
        let on = std::env::var_os("OPENCODE_BROWSER_FAULT_NO_MEMORY").is_some_and(|v| v == "1");
        if on && !MEMORY.swap(true, Ordering::Relaxed) { Err(super::UnpackError::Memory) } else { Ok(()) }
    }

    pub(super) fn write() -> std::io::Result<()> {
        let fail_at = std::env::var_os("OPENCODE_BROWSER_FAULT_DISK_FULL").and_then(|n| n.to_str()?.parse::<u64>().ok());
        if fail_at != Some(WRITES.fetch_add(1, Ordering::Relaxed) + 1) {
            return Ok(());
        }
        #[cfg(windows)]
        return Err(std::io::Error::from_raw_os_error(112));
        #[cfg(unix)]
        return Err(std::io::Error::from_raw_os_error(libc::ENOSPC));
    }
}

impl UnpackError {
    /// How the install ends (when the download's reader didn't fail first): a broken archive is
    /// never resumed, a failed write is.
    pub(crate) fn cut(self) -> Cut {
        match self {
            UnpackError::Format => Cut::Rejected(Fault::Corrupt),
            UnpackError::Write(msg) => Cut::Failed(msg),
            UnpackError::Memory => Cut::Failed(Fault::NoMemory),
        }
    }
}

/// Grants `ALL RESTRICTED APPLICATION PACKAGES` (`S-1-15-2-2`) and `ALL APPLICATION PACKAGES`
/// (`S-1-15-2-1`) inherited read/execute (`(OI)(CI)(RX)`) strictly on the versioned Windows
/// browser engine folder (`OpenCode Browser Engine/`) using handle-based Win32 security APIs
/// (`CreateFileW` with `FILE_FLAG_OPEN_REPARSE_POINT` + `GetSecurityInfo` + `SetSecurityInfo`).
///
/// Security invariants:
/// - Scoped strictly to an engine directory containing `opencode-browser-engine.exe` and
///   `libcef.dll`; never touches parent directories (`<version>`, `browser-engine`, `%LOCALAPPDATA%`).
/// - Refuses any directory or child that is a reparse point / junction / symlink (TOCTOU-safe via
///   `FILE_FLAG_OPEN_REPARSE_POINT` + `GetFileInformationByHandle` on the open handle).
/// - Fails closed on volumes without persistent ACLs (FAT32/exFAT) or permission errors: callers
///   reject the install or refuse to launch rather than ever falling back to `no_sandbox`.
/// - Read-only fast path on subsequent launches: opens `dir` with `READ_CONTROL` only and returns
///   `Ok(())` without writing NTFS metadata when both ACEs are already present.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn grant_sandbox_rx(dir: &Path) -> std::io::Result<()> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    use std::path::PathBuf;
    use windows::Win32::Foundation::{CloseHandle, HANDLE, HLOCAL, LocalFree};
    use windows::Win32::Security::Authorization::{
        ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GetExplicitEntriesFromAclW, GetSecurityInfo,
        GRANT_ACCESS, SE_FILE_OBJECT, SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows::Win32::Security::{
        ACL, CONTAINER_INHERIT_ACE, DACL_SECURITY_INFORMATION, EqualSid, OBJECT_INHERIT_ACE,
        PSECURITY_DESCRIPTOR, PSID,
    };
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY,
        FILE_ATTRIBUTE_REPARSE_POINT, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        FILE_GENERIC_EXECUTE, FILE_GENERIC_READ, FILE_SHARE_DELETE, FILE_SHARE_READ,
        FILE_SHARE_WRITE, GetFileInformationByHandle, GetVolumeInformationByHandleW,
        OPEN_EXISTING, READ_CONTROL, WRITE_DAC,
    };
    use windows::core::{PCWSTR, PWSTR};

    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    const MAX_DEPTH: usize = 4;

    struct OwnedHandle(HANDLE);
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                // SAFETY: `self.0` is an owned Win32 handle from `CreateFileW`.
                unsafe {
                    let _ = CloseHandle(self.0);
                }
            }
        }
    }

    struct OwnedSids(Vec<PSID>);
    impl Drop for OwnedSids {
        fn drop(&mut self) {
            for psid in self.0.drain(..) {
                if !psid.0.is_null() {
                    // SAFETY: allocated by `ConvertStringSidToSidW`.
                    unsafe {
                        let _ = LocalFree(Some(HLOCAL(psid.0)));
                    }
                }
            }
        }
    }

    let open_no_reparse = |path: &Path, access: u32, expect_dir: Option<bool>| -> std::io::Result<(OwnedHandle, bool)> {
        let wide: Vec<u16> = OsStr::new(path).encode_wide().chain(std::iter::once(0)).collect();
        // SAFETY: NUL-terminated UTF-16 path; `FILE_FLAG_OPEN_REPARSE_POINT` prevents following junctions/symlinks.
        let raw = unsafe {
            CreateFileW(
                PCWSTR(wide.as_ptr()),
                access,
                FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE,
                None,
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                None,
            )
        }
        .map_err(|e| std::io::Error::new(std::io::ErrorKind::PermissionDenied, format!("open {}: {e}", path.display())))?;
        let owned = OwnedHandle(raw);
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `owned.0` is a valid open handle.
        unsafe { GetFileInformationByHandle(owned.0, &mut info) }.map_err(|e| {
            std::io::Error::other(format!("inspect {}: {e}", path.display()))
        })?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                format!("refusing to set sandbox ACL on reparse point {}", path.display()),
            ));
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        if let Some(want_dir) = expect_dir
            && is_dir != want_dir
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("unexpected file type for {}", path.display()),
            ));
        }
        Ok((owned, is_dir))
    };

    // Fast path: open `dir` with `FILE_FLAG_OPEN_REPARSE_POINT` BEFORE inspecting any child,
    // so a planted junction at `dir` is rejected before any path resolution under it.
    let (ro_handle, _) = open_no_reparse(dir, READ_CONTROL.0, Some(true))?;
    // Guardrail: never touch a folder that isn't an engine bundle or CEF runtime directory
    // (full bundle has `libcef.dll` + `opencode-browser-engine.exe`; CEF-only cache has `libcef.dll` + `dxcompiler.dll`).
    let _ = open_no_reparse(&dir.join("libcef.dll"), READ_CONTROL.0, Some(false))?;
    if open_no_reparse(&dir.join("opencode-browser-engine.exe"), READ_CONTROL.0, Some(false)).is_err() {
        let _ = open_no_reparse(&dir.join("dxcompiler.dll"), READ_CONTROL.0, Some(false))?;
    }
    let mut fs_flags = 0u32;
    // SAFETY: `ro_handle.0` is an open directory handle.
    unsafe { GetVolumeInformationByHandleW(ro_handle.0, None, None, None, Some(&mut fs_flags), None) }
        .map_err(|e| std::io::Error::other(format!("query volume flags for {}: {e}", dir.display())))?;
    if (fs_flags & FILE_PERSISTENT_ACLS) == 0 {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Unsupported,
            "volume does not support NTFS ACLs required for the browser sandbox",
        ));
    }

    let mut sids = OwnedSids(Vec::with_capacity(2));
    for sid_str in ["S-1-15-2-2", "S-1-15-2-1"] {
        let sid_wide: Vec<u16> = sid_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut psid = PSID::default();
        // SAFETY: well-known SID string; freed by `OwnedSids::drop`.
        unsafe { ConvertStringSidToSidW(PCWSTR(sid_wide.as_ptr()), &mut psid) }.map_err(|e| {
            std::io::Error::other(format!("convert SID {sid_str}: {e}"))
        })?;
        if psid.0.is_null() {
            return Err(std::io::Error::other(format!("null SID for {sid_str}")));
        }
        sids.0.push(psid);
    }

    let rx_mask = (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0;
    let dir_inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;

    let missing_sids = |handle: HANDLE, need_inherit: bool| -> std::io::Result<Vec<PSID>> {
        let mut old_dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `handle` is open with `READ_CONTROL`; `sd` is freed before returning.
        let rc = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut old_dacl),
                None,
                Some(&mut sd),
            )
        };
        if rc.0 != 0 {
            return Err(std::io::Error::from_raw_os_error(rc.0 as i32));
        }
        let mut missing = sids.0.clone();
        if !old_dacl.is_null() {
            let mut count = 0u32;
            let mut existing: *mut EXPLICIT_ACCESS_W = std::ptr::null_mut();
            // SAFETY: `old_dacl` is owned by `sd`; `existing` freed immediately below.
            if unsafe { GetExplicitEntriesFromAclW(old_dacl, &mut count, &mut existing) }.0 == 0
                && !existing.is_null()
            {
                // SAFETY: `GetExplicitEntriesFromAclW` initializes `count` entries.
                let slice = unsafe { std::slice::from_raw_parts(existing, count as usize) };
                missing.retain(|&want| {
                    !slice.iter().any(|e| {
                        e.grfAccessMode == GRANT_ACCESS
                            && (e.grfAccessPermissions & rx_mask) == rx_mask
                            && (!need_inherit || (e.grfInheritance & dir_inherit) == dir_inherit)
                            && e.Trustee.TrusteeForm == TRUSTEE_IS_SID
                            && !e.Trustee.ptstrName.0.is_null()
                            && unsafe { EqualSid(PSID(e.Trustee.ptstrName.0.cast()), want) }.is_ok()
                    })
                });
                // SAFETY: allocated by `GetExplicitEntriesFromAclW`.
                unsafe {
                    let _ = LocalFree(Some(HLOCAL(existing.cast())));
                }
            }
        }
        if !sd.0.is_null() {
            // SAFETY: allocated by `GetSecurityInfo`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
        Ok(missing)
    };

    if missing_sids(ro_handle.0, true)?.is_empty() {
        return Ok(());
    }
    drop(ro_handle);

    let grant_on_handle = |handle: HANDLE, is_dir: bool| -> std::io::Result<()> {
        let mut old_dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `handle` is open with `READ_CONTROL | WRITE_DAC`.
        let rc = unsafe {
            GetSecurityInfo(
                handle,
                SE_FILE_OBJECT,
                DACL_SECURITY_INFORMATION,
                None,
                None,
                Some(&mut old_dacl),
                None,
                Some(&mut sd),
            )
        };
        if rc.0 != 0 {
            return Err(std::io::Error::from_raw_os_error(rc.0 as i32));
        }
        let inherit = if is_dir { dir_inherit } else { Default::default() };
        let entries: Vec<EXPLICIT_ACCESS_W> = sids
            .0
            .iter()
            .map(|&psid| EXPLICIT_ACCESS_W {
                grfAccessPermissions: rx_mask,
                grfAccessMode: GRANT_ACCESS,
                grfInheritance: inherit,
                Trustee: TRUSTEE_W {
                    pMultipleTrustee: std::ptr::null_mut(),
                    MultipleTrusteeOperation: Default::default(),
                    TrusteeForm: TRUSTEE_IS_SID,
                    TrusteeType: Default::default(),
                    ptstrName: PWSTR(psid.0.cast()),
                },
            })
            .collect();
        let mut new_dacl: *mut ACL = std::ptr::null_mut();
        // SAFETY: `entries` and `old_dacl` are valid for this call; `new_dacl` freed below.
        let acl_rc = unsafe { SetEntriesInAclW(Some(&entries), Some(old_dacl), &mut new_dacl) };
        let set_res = if acl_rc.0 != 0 || new_dacl.is_null() {
            Err(std::io::Error::from_raw_os_error(acl_rc.0 as i32))
        } else {
            // SAFETY: handle-based DACL update cannot be redirected by path-swap races.
            let set_rc = unsafe {
                SetSecurityInfo(
                    handle,
                    SE_FILE_OBJECT,
                    DACL_SECURITY_INFORMATION,
                    None,
                    None,
                    Some(new_dacl),
                    None,
                )
            };
            // SAFETY: allocated by `SetEntriesInAclW`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(new_dacl.cast())));
            }
            if set_rc.0 == 0 {
                Ok(())
            } else {
                Err(std::io::Error::from_raw_os_error(set_rc.0 as i32))
            }
        };
        if !sd.0.is_null() {
            // SAFETY: allocated by `GetSecurityInfo`.
            unsafe {
                let _ = LocalFree(Some(HLOCAL(sd.0)));
            }
        }
        set_res
    };

    // Apply handle-based ACL on `dir` and all direct children (never following reparse points).
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                format!("engine directory nesting exceeds limit at {}", cur.display()),
            ));
        }
        let is_dir = if depth > 0 {
            let (ro, is_dir) = open_no_reparse(&cur, READ_CONTROL.0, None)?;
            let needs_grant = !missing_sids(ro.0, is_dir)?.is_empty();
            drop(ro);
            if needs_grant {
                let (handle, is_dir) = open_no_reparse(&cur, (READ_CONTROL | WRITE_DAC).0, Some(is_dir))?;
                grant_on_handle(handle.0, is_dir)?;
                drop(handle);
            }
            is_dir
        } else {
            let (handle, is_dir) = open_no_reparse(&cur, (READ_CONTROL | WRITE_DAC).0, Some(true))?;
            grant_on_handle(handle.0, is_dir)?;
            drop(handle);
            is_dir
        };
        if is_dir {
            for entry in std::fs::read_dir(&cur)? {
                let entry = entry?;
                stack.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(())
}
