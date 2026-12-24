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
    /// It isn't an archive this unpacks, or the stream under it failed.
    Format,
    /// Writing a file failed.
    Write(Fault),
    /// The decoder or its buffer couldn't get memory (a computer out of commit).
    Memory,
}

/// Unpacks `archive` into `dest` (a fresh staging directory owned by the caller), calling `unpacked`
/// with each file's path once whole and closed. Verifies trailing zero blocks and zstd termination.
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
        on_progress: None,
    };
    tar_zst::unpack_reader_with(archive, dest, policy, hooks).map_err(|err| match err.kind() {
        tar_zst::ErrorKind::Format(_) => UnpackError::Format,
        tar_zst::ErrorKind::Write { source, .. } => UnpackError::Write(err_write(source)),
        tar_zst::ErrorKind::Memory(_) => UnpackError::Memory,
    })
}

/// Harness builds only (`faults` feature): injects disk-full and OOM unpack faults for UI verification.
#[cfg(feature = "faults")]
mod fault {
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

    static WRITES: AtomicU64 = AtomicU64::new(0);
    static MEMORY: AtomicBool = AtomicBool::new(false);
    static NO_MEMORY: OnceLock<bool> = OnceLock::new();
    static DISK_FULL: OnceLock<Option<u64>> = OnceLock::new();

    pub(super) fn memory() -> Result<(), super::UnpackError> {
        let on = *NO_MEMORY.get_or_init(|| {
            std::env::var_os("OPENCODE_BROWSER_FAULT_NO_MEMORY").is_some_and(|v| v == "1")
        });
        if on && !MEMORY.swap(true, Ordering::Relaxed) { Err(super::UnpackError::Memory) } else { Ok(()) }
    }

    pub(super) fn write() -> std::io::Result<()> {
        let fail_at = *DISK_FULL.get_or_init(|| {
            std::env::var_os("OPENCODE_BROWSER_FAULT_DISK_FULL").and_then(|n| n.to_str()?.parse::<u64>().ok())
        });
        let Some(fail_at) = fail_at else {
            return Ok(());
        };
        if fail_at != WRITES.fetch_add(1, Ordering::Relaxed) + 1 {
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
#[cfg(windows)]
#[allow(unsafe_code)]
pub(crate) fn grant_sandbox_rx(dir: &Path) -> std::io::Result<()> {
    use std::ffi::OsStr;
    use std::fs::{File, OpenOptions};
    use std::io::{Error, ErrorKind, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::FromRawHandle;
    use std::path::PathBuf;
    use windows::Win32::Foundation::{
        CloseHandle, GENERIC_ALL, GENERIC_EXECUTE, GENERIC_READ, HANDLE, HLOCAL, LocalFree,
        WIN32_ERROR,
    };
    use windows::Win32::Security::Authorization::{
        ConvertStringSidToSidW, EXPLICIT_ACCESS_W, GetSecurityInfo, GRANT_ACCESS, SE_FILE_OBJECT,
        SetEntriesInAclW, SetSecurityInfo, TRUSTEE_IS_SID, TRUSTEE_W,
    };
    use windows::Win32::Security::{
        ACCESS_ALLOWED_ACE, ACCESS_DENIED_ACE, ACE_FLAGS, ACE_HEADER, ACL, CONTAINER_INHERIT_ACE,
        DACL_SECURITY_INFORMATION, EqualSid, GetAce, GetLengthSid, INHERIT_ONLY_ACE, INHERITED_ACE,
        IsValidSid, NO_PROPAGATE_INHERIT_ACE, OBJECT_INHERIT_ACE, PSECURITY_DESCRIPTOR, PSID,
    };
    use windows::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, CreateFileW, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL,
        FILE_ATTRIBUTE_READONLY, FILE_ATTRIBUTE_REPARSE_POINT, FILE_BASIC_INFO,
        FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT, FILE_GENERIC_EXECUTE,
        FILE_GENERIC_READ, FILE_READ_ATTRIBUTES, FILE_READ_DATA, FILE_SHARE_DELETE,
        FILE_SHARE_READ, FILE_SHARE_WRITE, FILE_WRITE_ATTRIBUTES, FileBasicInfo,
        GetFileInformationByHandle, GetVolumeInformationByHandleW, OPEN_EXISTING, READ_CONTROL,
        SetFileInformationByHandle, WRITE_DAC,
    };
    use windows::core::{PCWSTR, PWSTR};

    const ACCESS_ALLOWED_ACE_TYPE: u8 = 0;
    const ACCESS_DENIED_ACE_TYPE: u8 = 1;
    const FILE_PERSISTENT_ACLS: u32 = 0x0000_0008;
    const MAX_DEPTH: usize = 4;
    const BLOCKED_ACL_MSG: &str = "sandbox permissions remain blocked after ACL update for ";
    const REPARSE_MSG: &str = "refusing to set sandbox ACL on reparse point ";
    const SID_HEADER_BYTES: usize = 8;

    struct OwnedHandle(HANDLE);
    impl OwnedHandle {
        fn into_file(self) -> File {
            let raw = self.0.0;
            std::mem::forget(self);
            // SAFETY: `raw` is a valid, non-null owned Win32 handle from `CreateFileW`.
            unsafe { File::from_raw_handle(raw) }
        }
    }
    impl Drop for OwnedHandle {
        fn drop(&mut self) {
            if !self.0.is_invalid() && !self.0.0.is_null() {
                // SAFETY: `self.0` is an owned Win32 handle from `CreateFileW`.
                unsafe { let _ = CloseHandle(self.0); }
            }
        }
    }

    struct OwnedLocal(*mut core::ffi::c_void);
    impl Drop for OwnedLocal {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: allocated by Win32 `LocalAlloc`-family security APIs.
                unsafe { let _ = LocalFree(Some(HLOCAL(self.0))); }
            }
        }
    }

    struct OwnedSids(Vec<PSID>);
    impl Drop for OwnedSids {
        fn drop(&mut self) {
            for psid in self.0.drain(..) {
                drop(OwnedLocal(psid.0));
            }
        }
    }

    let is_access_denied = |e: &Error| {
        e.kind() == ErrorKind::PermissionDenied && !e.to_string().starts_with(REPARSE_MSG)
    };

    let open_no_reparse_info = |path: &Path, access: u32, expect_dir: Option<bool>| -> std::io::Result<(OwnedHandle, BY_HANDLE_FILE_INFORMATION)> {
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
        .map_err(|e| {
            let kind = WIN32_ERROR::from_error(&e)
                .map_or(ErrorKind::Other, |code| Error::from_raw_os_error(code.0 as i32).kind());
            Error::new(kind, format!("open {}: {e}", path.display()))
        })?;
        let owned = OwnedHandle(raw);
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        // SAFETY: `owned.0` is a valid open handle.
        unsafe { GetFileInformationByHandle(owned.0, &mut info) }
            .map_err(|e| Error::other(format!("inspect {}: {e}", path.display())))?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT.0) != 0 {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("{REPARSE_MSG}{}", path.display()),
            ));
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        if let Some(want_dir) = expect_dir && is_dir != want_dir {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("unexpected file type for {}", path.display()),
            ));
        }
        Ok((owned, info))
    };

    let open_no_reparse = |path: &Path, access: u32, expect_dir: Option<bool>| -> std::io::Result<(OwnedHandle, bool, u32)> {
        let (owned, info) = open_no_reparse_info(path, access, expect_dir)?;
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0;
        Ok((owned, is_dir, info.nNumberOfLinks))
    };

    let unshare_hardlink = |path: &Path, seq: &mut u32| -> std::io::Result<bool> {
        let (handle, info) = open_no_reparse_info(path, (FILE_READ_DATA | FILE_READ_ATTRIBUTES).0, None)?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) != 0 || info.nNumberOfLinks <= 1 {
            return Ok(false);
        }
        let Some(parent) = path.parent() else {
            return Ok(false);
        };
        let pid = std::process::id();
        let mut created = None;
        for _ in 0..32 {
            let n = *seq;
            *seq = seq.wrapping_add(1);
            let candidate = parent.join(format!(".{pid}.{n}.unshare.tmp"));
            match OpenOptions::new().write(true).create_new(true).open(&candidate) {
                Ok(file) => {
                    created = Some((candidate, file));
                    break;
                }
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e),
            }
        }
        let Some((tmp, mut dst)) = created else {
            return Err(Error::new(
                ErrorKind::AlreadyExists,
                format!("could not allocate temp file to unshare {}", path.display()),
            ));
        };
        let mut src = handle.into_file();
        let copy_res = std::io::copy(&mut src, &mut dst).and_then(|_| dst.flush());
        drop(dst);
        drop(src);
        if let Err(e) = copy_res {
            std::fs::remove_file(&tmp).ok();
            return Err(e);
        }
        let set_attrs = |h: HANDLE, attrs: u32| -> std::io::Result<()> {
            let basic = FILE_BASIC_INFO { FileAttributes: attrs, ..Default::default() };
            // SAFETY: `h` is an open non-reparse file handle with `FILE_WRITE_ATTRIBUTES`.
            unsafe {
                SetFileInformationByHandle(
                    h,
                    FileBasicInfo,
                    (&raw const basic).cast(),
                    size_of::<FILE_BASIC_INFO>() as u32,
                )
            }
            .map_err(|e| Error::other(format!("set file attributes {}: {e}", path.display())))
        };
        let rename_res = match std::fs::rename(&tmp, path) {
            Ok(()) => Ok(()),
            Err(e)
                if e.kind() == ErrorKind::PermissionDenied
                    && (info.dwFileAttributes & FILE_ATTRIBUTE_READONLY.0) != 0 =>
            {
                match open_no_reparse_info(
                    path,
                    (FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES).0,
                    Some(false),
                ) {
                    Ok((attr_handle, attr_info))
                        if (attr_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY.0) == 0
                            && attr_info.nNumberOfLinks > 1 =>
                    {
                        let orig_attrs = attr_info.dwFileAttributes;
                        let cleared = orig_attrs & !FILE_ATTRIBUTE_READONLY.0;
                        let next_attrs = if cleared == 0 { FILE_ATTRIBUTE_NORMAL.0 } else { cleared };
                        if (orig_attrs & FILE_ATTRIBUTE_READONLY.0) != 0
                            && set_attrs(attr_handle.0, next_attrs).is_ok()
                        {
                            let retry = std::fs::rename(&tmp, path);
                            // Attempt to restore the shared MFT record's original attributes via the retained handle.
                            let restore = set_attrs(attr_handle.0, orig_attrs);
                            return match retry {
                                Ok(()) => restore.map(|()| true),
                                Err(rename_err) => {
                                    std::fs::remove_file(&tmp).ok();
                                    Err(rename_err)
                                }
                            };
                        }
                        Err(e)
                    }
                    Ok(_) => Err(e),
                    Err(open_err) => Err(if open_err.to_string().starts_with(REPARSE_MSG) { open_err } else { e }),
                }
            }
            Err(e) => Err(e),
        };
        if let Err(e) = rename_res {
            std::fs::remove_file(&tmp).ok();
            return Err(e);
        }
        Ok(true)
    };

    let read_dacl = |handle: HANDLE| -> std::io::Result<(*mut ACL, OwnedLocal)> {
        let mut dacl: *mut ACL = std::ptr::null_mut();
        let mut sd = PSECURITY_DESCRIPTOR::default();
        // SAFETY: `handle` is open with `READ_CONTROL`; `sd` is owned by the returned `OwnedLocal`.
        let rc = unsafe {
            GetSecurityInfo(handle, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(&mut dacl), None, Some(&mut sd))
        };
        if rc.0 != 0 {
            return Err(Error::from_raw_os_error(rc.0 as i32));
        }
        Ok((dacl, OwnedLocal(sd.0)))
    };

    // Fast path: open `dir` with `FILE_FLAG_OPEN_REPARSE_POINT` BEFORE inspecting any child.
    let (ro_handle, _, _) = open_no_reparse(dir, READ_CONTROL.0, Some(true))?;
    // Guardrail: never touch a folder that isn't an engine bundle or CEF runtime directory.
    let _ = open_no_reparse(&dir.join("libcef.dll"), FILE_READ_ATTRIBUTES.0, Some(false))?;
    if open_no_reparse(&dir.join("opencode-browser-engine.exe"), FILE_READ_ATTRIBUTES.0, Some(false)).is_err() {
        let _ = open_no_reparse(&dir.join("dxcompiler.dll"), FILE_READ_ATTRIBUTES.0, Some(false))?;
    }
    let mut fs_flags = 0u32;
    // SAFETY: `ro_handle.0` is an open directory handle.
    unsafe { GetVolumeInformationByHandleW(ro_handle.0, None, None, None, Some(&mut fs_flags), None) }
        .map_err(|e| Error::other(format!("query volume flags for {}: {e}", dir.display())))?;
    if (fs_flags & FILE_PERSISTENT_ACLS) == 0 {
        return Err(Error::new(
            ErrorKind::Unsupported,
            "volume does not support NTFS ACLs required for the browser sandbox",
        ));
    }

    let mut sids = OwnedSids(Vec::with_capacity(2));
    for sid_str in ["S-1-15-2-2", "S-1-15-2-1"] {
        let sid_wide: Vec<u16> = sid_str.encode_utf16().chain(std::iter::once(0)).collect();
        let mut psid = PSID::default();
        // SAFETY: well-known SID string; freed by `OwnedSids::drop`.
        unsafe { ConvertStringSidToSidW(PCWSTR(sid_wide.as_ptr()), &mut psid) }
            .map_err(|e| Error::other(format!("convert SID {sid_str}: {e}")))?;
        if psid.0.is_null() {
            return Err(Error::other(format!("null SID for {sid_str}")));
        }
        sids.0.push(psid);
    }

    let rx_mask = (FILE_GENERIC_READ | FILE_GENERIC_EXECUTE).0;
    let dir_inherit = OBJECT_INHERIT_ACE | CONTAINER_INHERIT_ACE;

    let dacl_grants_rx = |dacl: *const ACL, want: PSID, need_inherit: bool, explicit_only: bool| -> bool {
        // SAFETY: `dacl` is a non-null `ACL` pointer owned by the caller's security descriptor.
        let ace_count = u32::from(unsafe { (*dacl).AceCount });
        let (mut self_bits, mut oi_bits, mut ci_bits) = (0u32, 0u32, 0u32);
        for i in 0..ace_count {
            let mut ace_ptr: *mut core::ffi::c_void = std::ptr::null_mut();
            // SAFETY: `dacl` is valid and `i < (*dacl).AceCount`.
            let ace_ok = unsafe { GetAce(dacl, i, &mut ace_ptr) }.is_ok();
            if !ace_ok || ace_ptr.is_null() {
                return false;
            }
            // SAFETY: `GetAce` returns a valid ACE starting with `ACE_HEADER`.
            let header = unsafe { std::ptr::read_unaligned(ace_ptr.cast::<ACE_HEADER>()) };
            let flags = ACE_FLAGS(u32::from(header.AceFlags));
            if explicit_only && flags.contains(INHERITED_ACE) {
                continue;
            }
            let ace_size = usize::from(header.AceSize);
            let (is_allow, sid_offset, mask) = match header.AceType {
                ACCESS_ALLOWED_ACE_TYPE => {
                    let ace = ace_ptr.cast::<ACCESS_ALLOWED_ACE>();
                    let sid_offset = std::mem::offset_of!(ACCESS_ALLOWED_ACE, SidStart);
                    if ace_size < size_of::<ACCESS_ALLOWED_ACE>() || ace_size < sid_offset + SID_HEADER_BYTES {
                        return false;
                    }
                    // SAFETY: `ace_size >= size_of::<ACCESS_ALLOWED_ACE>()`; unaligned read avoids alignment assumptions.
                    let mask = unsafe { std::ptr::read_unaligned(&raw const (*ace).Mask) };
                    (true, sid_offset, mask)
                }
                ACCESS_DENIED_ACE_TYPE => {
                    let ace = ace_ptr.cast::<ACCESS_DENIED_ACE>();
                    let sid_offset = std::mem::offset_of!(ACCESS_DENIED_ACE, SidStart);
                    if ace_size < size_of::<ACCESS_DENIED_ACE>() || ace_size < sid_offset + SID_HEADER_BYTES {
                        return false;
                    }
                    // SAFETY: `ace_size >= size_of::<ACCESS_DENIED_ACE>()`; unaligned read avoids alignment assumptions.
                    let mask = unsafe { std::ptr::read_unaligned(&raw const (*ace).Mask) };
                    (false, sid_offset, mask)
                }
                _ => continue,
            };
            // SAFETY: `sid_offset + SID_HEADER_BYTES <= ace_size`, keeping the pointer inside the ACE.
            let sid = PSID(unsafe { ace_ptr.cast::<u8>().add(sid_offset) }.cast());
            // SAFETY: `sid` has at least `SID_HEADER_BYTES` readable bytes inside the ACE.
            let valid_sid = unsafe { IsValidSid(sid) }.as_bool();
            if !valid_sid {
                return false;
            }
            // SAFETY: `IsValidSid(sid)` returned true above.
            let sid_len = unsafe { GetLengthSid(sid) } as usize;
            if sid_len > ace_size - sid_offset {
                return false;
            }
            // SAFETY: both `sid` (bounded by `ace_size`) and `want` (from `ConvertStringSidToSidW`) are valid SIDs.
            let same_sid = unsafe { EqualSid(sid, want) }.is_ok();
            if !same_sid {
                continue;
            }
            let mut mapped = mask;
            if (mapped & GENERIC_ALL.0) != 0 {
                mapped |= rx_mask;
            }
            if (mapped & GENERIC_READ.0) != 0 {
                mapped |= FILE_GENERIC_READ.0;
            }
            if (mapped & GENERIC_EXECUTE.0) != 0 {
                mapped |= FILE_GENERIC_EXECUTE.0;
            }
            let hits_self = !flags.contains(INHERIT_ONLY_ACE);
            let hits_oi = flags.contains(OBJECT_INHERIT_ACE);
            let hits_ci = flags.contains(CONTAINER_INHERIT_ACE);
            if is_allow {
                if hits_self {
                    self_bits |= mapped;
                }
                if !flags.contains(NO_PROPAGATE_INHERIT_ACE) {
                    if hits_oi {
                        oi_bits |= mapped;
                    }
                    if hits_ci {
                        ci_bits |= mapped;
                    }
                }
            } else if (mapped & rx_mask) != 0 && (hits_self || (need_inherit && (hits_oi || hits_ci))) {
                return false;
            }
        }
        (self_bits & rx_mask) == rx_mask
            && (!need_inherit || ((oi_bits & rx_mask) == rx_mask && (ci_bits & rx_mask) == rx_mask))
    };

    let missing_sids = |handle: HANDLE, need_inherit: bool, explicit_only: bool| -> std::io::Result<Vec<PSID>> {
        let (old_dacl, _sd) = read_dacl(handle)?;
        let mut missing = sids.0.clone();
        if !old_dacl.is_null() {
            missing.retain(|&want| !dacl_grants_rx(old_dacl.cast_const(), want, need_inherit, explicit_only));
        }
        Ok(missing)
    };

    // Only skip walking children when `dir` carries explicit `(OI)(CI)(RX)` stamped by this function.
    if missing_sids(ro_handle.0, true, true)?.is_empty() {
        return Ok(());
    }
    let root_effective_ok = missing_sids(ro_handle.0, true, false)?.is_empty();
    drop(ro_handle);

    let grant_on_handle = |path: &Path, handle: HANDLE, is_dir: bool| -> std::io::Result<()> {
        let (old_dacl, _sd) = read_dacl(handle)?;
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
        // SAFETY: `entries` and `old_dacl` are valid for this call; `new_dacl` freed by `_new_dacl`.
        let acl_rc = unsafe { SetEntriesInAclW(Some(&entries), Some(old_dacl), &mut new_dacl) };
        if acl_rc.0 != 0 || new_dacl.is_null() {
            return Err(Error::from_raw_os_error(acl_rc.0 as i32));
        }
        let _new_dacl = OwnedLocal(new_dacl.cast());
        // SAFETY: handle-based DACL update cannot be redirected by path-swap races.
        let set_rc = unsafe {
            SetSecurityInfo(handle, SE_FILE_OBJECT, DACL_SECURITY_INFORMATION, None, None, Some(new_dacl), None)
        };
        if set_rc.0 != 0 {
            return Err(Error::from_raw_os_error(set_rc.0 as i32));
        }
        if !missing_sids(handle, is_dir, false)?.is_empty() {
            return Err(Error::new(
                ErrorKind::PermissionDenied,
                format!("{BLOCKED_ACL_MSG}{}", path.display()),
            ));
        }
        Ok(())
    };

    // Apply handle-based ACL on `dir` and all descendants (never following reparse points).
    let mut seq = 0u32;
    let mut stack: Vec<(PathBuf, usize)> = vec![(dir.to_path_buf(), 0)];
    while let Some((cur, depth)) = stack.pop() {
        if depth > MAX_DEPTH {
            return Err(Error::new(
                ErrorKind::InvalidInput,
                format!("engine directory nesting exceeds limit at {}", cur.display()),
            ));
        }
        let (is_dir, n_links, needs_grant) = if depth > 0 {
            let (ro, is_dir, n_links) = match open_no_reparse(&cur, READ_CONTROL.0, None) {
                Ok(opened) => opened,
                Err(e) if is_access_denied(&e) => {
                    if unshare_hardlink(&cur, &mut seq)? {
                        open_no_reparse(&cur, READ_CONTROL.0, Some(false))?
                    } else {
                        return Err(e);
                    }
                }
                Err(e) => return Err(e),
            };
            let needs_grant = !missing_sids(ro.0, is_dir, false)?.is_empty();
            drop(ro);
            (is_dir, n_links, needs_grant)
        } else {
            (true, 1, true)
        };
        if needs_grant {
            let grant_res = open_no_reparse(&cur, (READ_CONTROL | WRITE_DAC).0, Some(is_dir))
                .and_then(|(handle, _, _)| grant_on_handle(&cur, handle.0, is_dir));
            match grant_res {
                Ok(()) => {}
                Err(e)
                    if depth == 0
                        && root_effective_ok
                        && is_access_denied(&e)
                        && !e.to_string().starts_with(BLOCKED_ACL_MSG) => {}
                Err(e) if !is_dir && n_links > 1 && is_access_denied(&e) => {
                    if !unshare_hardlink(&cur, &mut seq)? {
                        return Err(e);
                    }
                    let (ro, _, _) = open_no_reparse(&cur, READ_CONTROL.0, Some(false))?;
                    let still_missing = !missing_sids(ro.0, false, false)?.is_empty();
                    drop(ro);
                    if still_missing {
                        let (handle, _, _) = open_no_reparse(&cur, (READ_CONTROL | WRITE_DAC).0, Some(false))?;
                        grant_on_handle(&cur, handle.0, false)?;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        if is_dir {
            for entry in std::fs::read_dir(&cur)? {
                let entry = entry?;
                if entry.file_type()?.is_symlink() {
                    return Err(Error::new(
                        ErrorKind::PermissionDenied,
                        format!("{REPARSE_MSG}{}", entry.path().display()),
                    ));
                }
                stack.push((entry.path(), depth + 1));
            }
        }
    }
    Ok(())
}
