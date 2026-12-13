//! Bundle swap and retirement on Windows.
//!
//! Preferred path (`Mode::Transacted`): both directory renames commit together in one Kernel
//! Transaction Manager (KTM / TxF) transaction (`Swap`), so the install path is never absent, and
//! retirement unlinks the previous bundle inside a transaction guarded by an exclusive-write handle
//! on its executable.
//!
//! Runtime fallback (`Mode::Plain`): TxF exists only on local NTFS and can be disabled by policy
//! or blocked by filter drivers; Windows Dev Drives (ReFS), exFAT/FAT32 and network shares return
//! not-supported errors either on `CreateTransaction` or on the first transacted file call that
//! enlists the volume. On those exact error codes (`tx_not_supported`), `publish` and `retire`
//! drop the unused transaction and run `PlainSwap` / `retire_plain`:
//! - Each same-volume `fs::rename` is metadata-atomic on its own, so neither `root`, `stage` nor
//!   `previous` is ever half-written or mixed.
//! - **Weaker guarantee on the plain path:** `root` is briefly absent between `MoveOldAside` and
//!   `PlaceNew` (microseconds in normal operation, or until repaired if the helper is killed at
//!   `OldAside`). A launch aimed at `root\opencode-desktop.exe` in that instant fails honestly at
//!   OS `CreateProcessW` (`ERROR_FILE_NOT_FOUND` / `ERROR_PATH_NOT_FOUND`) rather than ever
//!   starting half a bundle. If `PlaceNew` returns an error, `RestoreOld` puts `previous` back at
//!   `root`; if the helper is killed at `OldAside`, `windows::repair_interrupted` restores `root`
//!   from the verified stage or `previous` before any `.old-*` folder can be retired.
//! - Plain retirement opens `old\opencode-desktop.exe` for exclusive write (`FILE_SHARE_DELETE`
//!   only) before touching any sibling file: a mapped executable refuses with
//!   `ERROR_SHARING_VIOLATION`, keeping every asset intact; once opened, the executable is
//!   unlinked first before closing the guard handle and removing the remaining files.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::io::Read as _;
use std::os::windows::{
    ffi::{OsStrExt, OsStringExt},
    fs::{MetadataExt, OpenOptionsExt},
    io::{AsRawHandle, FromRawHandle, OwnedHandle},
};
use std::{fs, io, mem, path::Path, ptr};

use serde::{Deserialize, Serialize};
use sha2::{Digest as _, Sha256};
use windows_sys::Win32::{
    Foundation::{
        CloseHandle, ERROR_CALL_NOT_IMPLEMENTED, ERROR_INVALID_FUNCTION, ERROR_INVALID_PARAMETER,
        ERROR_LOCK_VIOLATION, ERROR_NO_MORE_FILES, ERROR_NOT_SUPPORTED, ERROR_NOT_SUPPORTED_ON_DAX,
        ERROR_RM_DISCONNECTED, ERROR_RM_NOT_ACTIVE, ERROR_SHARING_VIOLATION,
        ERROR_TRANSACTED_MAPPING_UNSUPPORTED_REMOTE, ERROR_TRANSACTIONAL_OPEN_NOT_ALLOWED,
        ERROR_TRANSACTIONMANAGER_NOT_FOUND, ERROR_TRANSACTIONMANAGER_NOT_ONLINE,
        ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE, GENERIC_WRITE, INVALID_HANDLE_VALUE, WAIT_OBJECT_0,
    },
    Storage::FileSystem::*,
    System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Mode {
    Transacted,
    Plain,
}

impl Mode {
    pub(crate) fn label(self) -> &'static str {
        match self {
            Self::Transacted => "transacted",
            Self::Plain => "plain-fallback",
        }
    }
}

fn wide(p: &Path) -> Vec<u16> {
    p.as_os_str().encode_wide().chain([0]).collect()
}

fn check(ok: i32) -> io::Result<()> {
    if ok == 0 { Err(io::Error::last_os_error()) } else { Ok(()) }
}

/// Only explicit "KTM / TxF not supported or disabled on this volume" codes fall back to plain
/// renames. Sharing, locking, permission, missing-path, conflict and disk-space errors are real
/// failures and never fall back.
fn tx_not_supported(err: &io::Error) -> bool {
    let Some(code) = err.raw_os_error().and_then(|c| u32::try_from(c).ok()) else { return false };
    matches!(
        code,
        ERROR_INVALID_FUNCTION
            | ERROR_NOT_SUPPORTED
            | ERROR_CALL_NOT_IMPLEMENTED
            | ERROR_NOT_SUPPORTED_ON_DAX
            | ERROR_TRANSACTIONMANAGER_NOT_FOUND
            | ERROR_TRANSACTIONMANAGER_NOT_ONLINE
            | ERROR_RM_NOT_ACTIVE
            | ERROR_RM_DISCONNECTED
            | ERROR_TRANSACTIONS_UNSUPPORTED_REMOTE
            | ERROR_TRANSACTIONAL_OPEN_NOT_ALLOWED
            | ERROR_TRANSACTED_MAPPING_UNSUPPORTED_REMOTE
    )
}

/// Proof-only fault switch for forcing the non-transacted fallback path on an NTFS machine.
///
/// Guaranteed absent from shipping builds by two independent compile-time gates:
/// 1. `#[cfg(debug_assertions)]`: `[profile.release]` (`Cargo.toml`) compiles with Cargo's
///    default `debug-assertions = false`, eliminating this function and its call sites from the
///    compiled binary.
/// 2. `build_channel() == "local"` (`option_env!("OPENCODE_RUNE_BUILD_CHANNEL")`): release CI
///    sets `"dev"` or `"stable"`, so even an optimized build with assertions enabled ignores it.
#[cfg(debug_assertions)]
fn debug_txf_fault(at_create: bool) -> Option<io::Error> {
    if crate::build_channel() != "local" {
        return None;
    }
    let mode = std::env::var_os("OPENCODE_RUNE_DISABLE_TXF")?;
    let s = mode.to_string_lossy();
    match (at_create, s.as_ref()) {
        (true, "create") => Some(io::Error::from_raw_os_error(ERROR_RM_NOT_ACTIVE as i32)),
        (false, "1" | "enlist") => Some(io::Error::from_raw_os_error(ERROR_NOT_SUPPORTED as i32)),
        _ => None,
    }
}

struct Transaction(OwnedHandle);

impl Transaction {
    fn begin() -> io::Result<Self> {
        #[cfg(debug_assertions)]
        if let Some(err) = debug_txf_fault(true) {
            return Err(err);
        }
        // SAFETY: default transaction options, no borrowed pointers. Closing the handle before
        // commit (including process termination) rolls the transaction back.
        let h = unsafe { CreateTransaction(ptr::null_mut(), ptr::null_mut(), 0, 0, 0, 0, ptr::null()) };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateTransaction` succeeded and returned a valid, owned transaction handle.
        Ok(Self(unsafe { OwnedHandle::from_raw_handle(h) }))
    }

    fn rename(&self, from: &Path, to: &Path) -> io::Result<()> {
        #[cfg(debug_assertions)]
        if let Some(err) = debug_txf_fault(false) {
            return Err(err);
        }
        // SAFETY: NUL-terminated paths and a live transaction handle; no progress callback.
        check(unsafe { MoveFileTransactedW(wide(from).as_ptr(), wide(to).as_ptr(), None, ptr::null(), 0, self.0.as_raw_handle()) })
    }

    fn open_node(&self, path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
        #[cfg(debug_assertions)]
        if let Some(err) = debug_txf_fault(false) {
            return Err(err);
        }
        // SAFETY: NUL-terminated path and live transaction; `FILE_FLAG_OPEN_REPARSE_POINT`
        // prevents traversing junctions/symlinks and `FILE_FLAG_BACKUP_SEMANTICS` allows opening
        // directory handles directly so checks and deletion stay handle-bound.
        let h = unsafe {
            CreateFileTransactedW(
                wide(path).as_ptr(),
                access,
                share,
                ptr::null(),
                OPEN_EXISTING,
                FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
                ptr::null_mut(),
                self.0.as_raw_handle(),
                ptr::null(),
                ptr::null(),
            )
        };
        if h == INVALID_HANDLE_VALUE || h.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `CreateFileTransactedW` succeeded and returned a valid, owned handle.
        Ok(unsafe { OwnedHandle::from_raw_handle(h) })
    }

    fn commit(self) -> io::Result<()> {
        // SAFETY: `self.0` is a live transaction handle owned by `self`, committed once before drop.
        check(unsafe { CommitTransaction(self.0.as_raw_handle()) })
    }
}

/// Transacted swap states (`Mode::Transacted`).
enum Swap {
    Staged,
    OldAside,
    NewPlaced,
    Published,
}
enum Effect {
    SetOldAside,
    PlaceNew,
    Publish,
    Done,
}
impl Swap {
    fn step(self) -> (Self, Effect) {
        match self {
            Self::Staged => (Self::OldAside, Effect::SetOldAside),
            Self::OldAside => (Self::NewPlaced, Effect::PlaceNew),
            Self::NewPlaced => (Self::Published, Effect::Publish),
            Self::Published => (self, Effect::Done),
        }
    }
}

/// Non-transacted swap states (`Mode::Plain`; see module docs for the weaker between-rename window).
enum PlainSwap {
    Staged,
    OldAside,
    Placing,
    RollingBack,
    Finished,
}
enum PlainEvent {
    Advanced,
    Failed,
}
enum PlainEffect {
    MoveOldAside,
    PlaceNew,
    RestoreOld,
    Done,
}
impl PlainSwap {
    fn step(self, event: PlainEvent) -> (Self, PlainEffect) {
        match (self, event) {
            (Self::Staged, PlainEvent::Advanced) => (Self::OldAside, PlainEffect::MoveOldAside),
            (Self::OldAside, PlainEvent::Advanced) => (Self::Placing, PlainEffect::PlaceNew),
            (Self::Placing, PlainEvent::Advanced) => (Self::Finished, PlainEffect::Done),
            (Self::Placing, PlainEvent::Failed) => (Self::RollingBack, PlainEffect::RestoreOld),
            _ => (Self::Finished, PlainEffect::Done),
        }
    }
}

pub(crate) fn publish(root: &Path, stage: &Path, previous: &Path) -> io::Result<Mode> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => return publish_plain(root, stage, previous).map(|()| Mode::Plain),
        Err(e) => return Err(e),
    };
    let mut state = Swap::Staged;
    loop {
        let (next, effect) = state.step();
        match effect {
            Effect::SetOldAside => {
                if let Err(e) = tx.rename(root, previous) {
                    drop(tx);
                    if tx_not_supported(&e) {
                        return publish_plain(root, stage, previous).map(|()| Mode::Plain);
                    }
                    return Err(e);
                }
            }
            Effect::PlaceNew => tx.rename(stage, root)?,
            Effect::Publish => return tx.commit().map(|()| Mode::Transacted),
            Effect::Done => return Ok(Mode::Transacted),
        }
        state = next;
    }
}

fn publish_plain(root: &Path, stage: &Path, previous: &Path) -> io::Result<()> {
    let mut state = PlainSwap::Staged;
    let mut event = PlainEvent::Advanced;
    let mut err: Option<io::Error> = None;
    loop {
        let (next, effect) = state.step(event);
        state = next;
        event = PlainEvent::Advanced;
        match effect {
            PlainEffect::MoveOldAside => fs::rename(root, previous)?,
            PlainEffect::PlaceNew => {
                if let Err(e) = fs::rename(stage, root) {
                    err = Some(e);
                    event = PlainEvent::Failed;
                }
            }
            PlainEffect::RestoreOld => {
                fs::rename(previous, root).ok();
            }
            PlainEffect::Done => return err.map_or(Ok(()), Err),
        }
    }
}

pub(crate) fn retire(old: &Path) -> io::Result<Mode> {
    let tx = match Transaction::begin() {
        Ok(tx) => tx,
        Err(e) if tx_not_supported(&e) => return retire_plain(old).map(|()| Mode::Plain),
        Err(e) => return Err(e),
    };
    if let Err(e) = unlink_node(Some(&tx), old, true) {
        drop(tx);
        if tx_not_supported(&e) {
            return retire_plain(old).map(|()| Mode::Plain);
        }
        return Err(e);
    }
    tx.commit().map(|()| Mode::Transacted)
}

fn retire_plain(old: &Path) -> io::Result<()> {
    unlink_node(None, old, true)
}

fn is_transient_lock(err: &io::Error) -> bool {
    err.raw_os_error()
        .and_then(|c| u32::try_from(c).ok())
        .is_some_and(|code| matches!(code, ERROR_SHARING_VIOLATION | ERROR_LOCK_VIOLATION))
}

/// Retires `old`, treating an already-absent folder as success and briefly retrying transient
/// sharing/lock violations (e.g. an antivirus scan finishing on a staged file).
pub(crate) fn retire_retrying(old: &Path) -> io::Result<Mode> {
    const TRIES: usize = 3;
    let mut attempt = 0;
    loop {
        match retire(old) {
            Ok(mode) => return Ok(mode),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Mode::Plain),
            Err(e) if attempt + 1 < TRIES && is_transient_lock(&e) => {
                attempt += 1;
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            Err(e) => return Err(e),
        }
    }
}

fn open_plain(path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
    // SAFETY: NUL-terminated path; `FILE_FLAG_OPEN_REPARSE_POINT` refuses following links/junctions
    // and `FILE_FLAG_BACKUP_SEMANTICS` allows opening directories directly by handle.
    let h = unsafe {
        CreateFileW(
            wide(path).as_ptr(),
            access,
            share,
            ptr::null(),
            OPEN_EXISTING,
            FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT,
            ptr::null_mut(),
        )
    };
    if h == INVALID_HANDLE_VALUE || h.is_null() {
        return Err(io::Error::last_os_error());
    }
    // SAFETY: `CreateFileW` succeeded and returned a valid, owned handle.
    Ok(unsafe { OwnedHandle::from_raw_handle(h) })
}

fn open_node(tx: Option<&Transaction>, path: &Path, access: u32, share: u32) -> io::Result<OwnedHandle> {
    match tx {
        Some(tx) => tx.open_node(path, access, share),
        None => open_plain(path, access, share),
    }
}

fn handle_attrs(h: &OwnedHandle) -> io::Result<u32> {
    let mut info = mem::MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
    // SAFETY: valid handle and writable `BY_HANDLE_FILE_INFORMATION` buffer.
    check(unsafe { GetFileInformationByHandle(h.as_raw_handle(), info.as_mut_ptr()) })?;
    // SAFETY: `GetFileInformationByHandle` succeeded and initialized `info`.
    Ok(unsafe { info.assume_init().dwFileAttributes })
}

fn clear_readonly(h: &OwnedHandle, attrs: u32) -> io::Result<()> {
    if attrs & FILE_ATTRIBUTE_READONLY == 0 {
        return Ok(());
    }
    let next = attrs & !FILE_ATTRIBUTE_READONLY;
    // `FILE_BASIC_INFO::FileAttributes == 0` means "leave attributes unchanged".
    let info = FILE_BASIC_INFO {
        CreationTime: 0,
        LastAccessTime: 0,
        LastWriteTime: 0,
        ChangeTime: 0,
        FileAttributes: if next == 0 { FILE_ATTRIBUTE_NORMAL } else { next },
    };
    // SAFETY: valid open handle with `FILE_WRITE_ATTRIBUTES` access and sized `FILE_BASIC_INFO`.
    check(unsafe {
        SetFileInformationByHandle(
            h.as_raw_handle(),
            FileBasicInfo,
            (&raw const info).cast(),
            mem::size_of::<FILE_BASIC_INFO>() as u32,
        )
    })
}

fn mark_delete(h: &OwnedHandle) -> io::Result<()> {
    let info = FILE_DISPOSITION_INFO { DeleteFile: true };
    // SAFETY: valid open handle with `DELETE` access and correctly sized `FILE_DISPOSITION_INFO`.
    check(unsafe {
        SetFileInformationByHandle(
            h.as_raw_handle(),
            FileDispositionInfo,
            (&raw const info).cast(),
            mem::size_of::<FILE_DISPOSITION_INFO>() as u32,
        )
    })
}

/// Enumerates direct child names from an already-open directory handle (`FileIdBothDirectoryInfo`),
/// avoiding path-based `read_dir` re-resolution while the directory handle stays pinned.
fn read_dir_handle(h: &OwnedHandle) -> io::Result<Vec<OsString>> {
    let mut names = Vec::new();
    // 8-byte aligned 16 KiB buffer satisfying `FILE_ID_BOTH_DIR_INFO` alignment.
    let mut buf = vec![0u64; 2048];
    let byte_len = buf.len() * mem::size_of::<u64>();
    loop {
        // SAFETY: valid directory handle and properly aligned writable buffer of `byte_len` bytes.
        let ok = unsafe {
            GetFileInformationByHandleEx(h.as_raw_handle(), FileIdBothDirectoryInfo, buf.as_mut_ptr().cast(), byte_len as u32)
        };
        if ok == 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_NO_MORE_FILES as i32) {
                break;
            }
            return Err(err);
        }
        // SAFETY: `buf` owns `byte_len` initialized bytes and outlives `bytes`.
        let bytes: &[u8] = unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), byte_len) };
        let mut off = 0usize;
        loop {
            if off + mem::size_of::<FILE_ID_BOTH_DIR_INFO>() > bytes.len() {
                break;
            }
            // SAFETY: `off` is 8-byte aligned (guaranteed by `NextEntryOffset`) and within `bytes`.
            let entry = unsafe { &*(bytes.as_ptr().add(off).cast::<FILE_ID_BOTH_DIR_INFO>()) };
            let name_bytes = entry.FileNameLength as usize;
            let name_off = off + mem::offset_of!(FILE_ID_BOTH_DIR_INFO, FileName);
            if name_bytes > 0 && name_off + name_bytes <= bytes.len() && name_bytes.is_multiple_of(2) {
                let units = name_bytes / 2;
                let mut wide_name = Vec::with_capacity(units);
                for i in 0..units {
                    wide_name.push(u16::from_le_bytes([bytes[name_off + i * 2], bytes[name_off + i * 2 + 1]]));
                }
                let name = OsString::from_wide(&wide_name);
                if name != "." && name != ".." {
                    names.push(name);
                }
            }
            if entry.NextEntryOffset == 0 {
                break;
            }
            let next = off.saturating_add(entry.NextEntryOffset as usize);
            if next <= off || next >= bytes.len() || !next.is_multiple_of(mem::align_of::<FILE_ID_BOTH_DIR_INFO>()) {
                break;
            }
            off = next;
        }
    }
    Ok(names)
}

/// Handle-bound, reparse-point-safe recursive delete.
///
/// Opens every node with `FILE_FLAG_OPEN_REPARSE_POINT` and without `FILE_SHARE_DELETE` (pinning
/// the opened directory and its ancestors against rename/swap while children are walked), verifies
/// `FILE_ATTRIBUTE_REPARSE_POINT == 0` on the open handle itself, and marks each file/directory
/// deleted via `SetFileInformationByHandle(FileDispositionInfo)` on that same handle.
/// At `is_root`, `opencode-desktop.exe` is first opened with exclusive `GENERIC_WRITE | DELETE`
/// (share `0`) and deleted before any sibling asset so a mapped executable fails fast intact.
fn unlink_node(tx: Option<&Transaction>, path: &Path, is_root: bool) -> io::Result<()> {
    let base_access = DELETE | FILE_LIST_DIRECTORY | FILE_READ_ATTRIBUTES;
    let h = open_node(tx, path, base_access | FILE_WRITE_ATTRIBUTES, FILE_SHARE_READ | FILE_SHARE_WRITE)
        .or_else(|e| if e.kind() == io::ErrorKind::PermissionDenied { open_node(tx, path, base_access, FILE_SHARE_READ | FILE_SHARE_WRITE) } else { Err(e) })?;
    let attrs = handle_attrs(&h)?;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("not following an update reparse point"));
    }
    if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        clear_readonly(&h, attrs)?;
    }
    if attrs & FILE_ATTRIBUTE_DIRECTORY == 0 {
        mark_delete(&h)?;
        return Ok(());
    }
    if is_root {
        let exe = path.join(super::EXE);
        let exe_open = open_node(tx, &exe, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0).or_else(|e| {
            if e.kind() != io::ErrorKind::PermissionDenied {
                return Err(e);
            }
            // A read-only executable refuses `GENERIC_WRITE`; clear the attribute on a share-0
            // handle (still refusing mapped images) before retrying exclusive delete.
            let attr_h = open_node(tx, &exe, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, 0)?;
            let exe_attrs = handle_attrs(&attr_h)?;
            if exe_attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other("not following an update reparse point"));
            }
            if exe_attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err(io::Error::other("update executable path is a directory"));
            }
            clear_readonly(&attr_h, exe_attrs)?;
            drop(attr_h);
            open_node(tx, &exe, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0)
        });
        match exe_open {
            Ok(exe_h) => {
                let exe_attrs = handle_attrs(&exe_h)?;
                if exe_attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                    return Err(io::Error::other("not following an update reparse point"));
                }
                if exe_attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                    return Err(io::Error::other("update executable path is a directory"));
                }
                mark_delete(&exe_h)?;
                drop(exe_h);
            }
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
        }
    }
    for name in read_dir_handle(&h)? {
        if is_root && name.to_string_lossy().eq_ignore_ascii_case(super::EXE) {
            continue;
        }
        unlink_node(tx, &path.join(name), false)?;
    }
    mark_delete(&h)
}

/// Handle-bound, reparse-point-safe single-file deletion.
///
/// Opens `path` with `FILE_FLAG_OPEN_REPARSE_POINT` and exclusive write/delete (`share = 0`) so
/// mapped executables and DLLs fail fast, verifies on the open handle that it is a regular
/// non-reparse file, clears read-only if needed, and marks it deleted via `FileDispositionInfo`.
pub(super) fn remove_file_safe(path: &Path) -> io::Result<()> {
    let h = match open_plain(path, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0) {
        Ok(h) => h,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
            let attr_h = match open_plain(path, FILE_READ_ATTRIBUTES | FILE_WRITE_ATTRIBUTES, 0) {
                Ok(h) => h,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(_) => return Err(e),
            };
            let attrs = handle_attrs(&attr_h)?;
            if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
                return Err(io::Error::other("not following an update reparse point"));
            }
            if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
                return Err(io::Error::other("expected a regular file, found a directory"));
            }
            if attrs & FILE_ATTRIBUTE_READONLY == 0 {
                return Err(e);
            }
            clear_readonly(&attr_h, attrs)?;
            drop(attr_h);
            match open_plain(path, GENERIC_WRITE | DELETE | FILE_READ_ATTRIBUTES, 0) {
                Ok(h) => h,
                Err(e2) if e2.kind() == io::ErrorKind::NotFound => return Ok(()),
                Err(e2) => return Err(e2),
            }
        }
        Err(e) => return Err(e),
    };
    let attrs = handle_attrs(&h)?;
    if attrs & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
        return Err(io::Error::other("not following an update reparse point"));
    }
    if attrs & FILE_ATTRIBUTE_DIRECTORY != 0 {
        return Err(io::Error::other("expected a regular file, found a directory"));
    }
    if attrs & FILE_ATTRIBUTE_READONLY != 0 {
        clear_readonly(&h, attrs)?;
    }
    mark_delete(&h)
}

/// Identifies a verified bundle across a same-volume rename on NTFS, ReFS (128-bit `FileIdInfo`),
/// and filesystems without stable file IDs (`exe_len` + `exe_sha256`, plus companion `dll_len` +
/// `dll_sha256` for packaged thin-launcher builds).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct BundleId {
    #[serde(default)]
    pub file_id: Option<String>,
    #[serde(default)]
    pub exe_len: u64,
    #[serde(default)]
    pub exe_sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dll_len: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dll_sha256: Option<String>,
}

pub(crate) fn identify(dir: &Path) -> io::Result<BundleId> {
    let dir_meta = fs::symlink_metadata(dir)?;
    if dir_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !dir_meta.is_dir() {
        return Err(io::Error::other("bundle directory is missing or a reparse point"));
    }
    let exe = dir.join(super::EXE);
    let meta = fs::symlink_metadata(&exe)?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
        return Err(io::Error::other("bundle executable is missing or a reparse point"));
    }
    let (exe_len, exe_sha256) = hash_file(&exe)?;
    let dll = dir.join(super::DLL);
    let (dll_path, dll_len, dll_sha256) = match fs::symlink_metadata(&dll) {
        Ok(dll_meta) => {
            if dll_meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !dll_meta.is_file() {
                return Err(io::Error::other("bundle library is not a regular file or is a reparse point"));
            }
            let (len, sha) = hash_file(&dll)?;
            (Some(dll.as_path()), Some(len), Some(sha))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => (None, None, None),
        Err(e) => return Err(e),
    };
    let file_id = bundle_file_id(dir, &exe, dll_path);
    Ok(BundleId { file_id, exe_len, exe_sha256, dll_len, dll_sha256 })
}

pub(crate) fn matches_id(dir: &Path, expected: &BundleId) -> bool {
    matches_id_inner(dir, expected, None)
}

/// Like [`matches_id`], but allows a legacy pre-DLL receipt (`dll_len == None && dll_sha256 == None`)
/// to match a thin-launcher directory only when `opencode-desktop.dll`'s PE version positively
/// equals `expected_version`.
pub(crate) fn matches_id_for_version(dir: &Path, expected: &BundleId, expected_version: &str) -> bool {
    matches_id_inner(dir, expected, Some(expected_version))
}

fn normalize_version(v: &str) -> &str {
    let trimmed = v.trim();
    trimmed.strip_prefix('v').unwrap_or(trimmed)
}

fn matches_id_inner(dir: &Path, expected: &BundleId, expected_version: Option<&str>) -> bool {
    let exe = dir.join(super::EXE);
    let Ok(dir_meta) = fs::symlink_metadata(dir) else { return false };
    let Ok(exe_meta) = fs::symlink_metadata(&exe) else { return false };
    if (dir_meta.file_attributes() | exe_meta.file_attributes()) & FILE_ATTRIBUTE_REPARSE_POINT != 0
        || !dir_meta.is_dir()
        || !exe_meta.is_file()
    {
        return false;
    }
    if expected.exe_len != 0 && exe_meta.len() != expected.exe_len {
        return false;
    }
    let dll = dir.join(super::DLL);
    let dll_meta = match fs::symlink_metadata(&dll) {
        Ok(m) => {
            if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !m.is_file() {
                return false;
            }
            Some(m)
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return false,
    };
    let expects_dll = expected.dll_len.is_some() || expected.dll_sha256.is_some();
    if expects_dll {
        let Some(dm) = &dll_meta else { return false };
        if let Some(want_len) = expected.dll_len
            && dm.len() != want_len
        {
            return false;
        }
    }
    // A legacy pre-DLL receipt cannot match a thin-launcher directory on `exe_sha256` or `dir/exe`
    // alone because `/Brepro` thin launchers are byte-identical across releases: require the
    // companion DLL's PE version to positively match `expected_version`.
    let legacy_thin = !expects_dll && dll_meta.is_some();
    let legacy_version_ok = || {
        let Some(want_ver) = expected_version.map(normalize_version).filter(|v| !v.is_empty()) else {
            return false;
        };
        win_install::bundle_version(dir).as_deref().map(normalize_version) == Some(want_ver)
    };
    if let Some(want) = &expected.file_id {
        if !legacy_thin
            && bundle_file_id(dir, &exe, dll_meta.is_some().then_some(dll.as_path())).as_ref() == Some(want)
        {
            return true;
        }
        if legacy_thin
            && (bundle_file_id(dir, &exe, Some(dll.as_path())).as_ref() == Some(want)
                || bundle_file_id(dir, &exe, None).as_ref() == Some(want))
            && legacy_version_ok()
        {
            return true;
        }
    }
    if expected.exe_sha256.is_empty()
        || !hash_file(&exe).is_ok_and(|(len, sha)| len == expected.exe_len && sha == expected.exe_sha256)
    {
        return false;
    }
    if legacy_thin {
        return legacy_version_ok();
    }
    if !expects_dll {
        return true;
    }
    let Some(want_dll_len) = expected.dll_len else { return false };
    let Some(want_dll_sha) = expected.dll_sha256.as_deref().filter(|s| !s.is_empty()) else {
        return false;
    };
    hash_file(&dll).is_ok_and(|(len, sha)| len == want_dll_len && sha == want_dll_sha)
}

fn bundle_file_id(dir: &Path, exe: &Path, dll: Option<&Path>) -> Option<String> {
    let dir_id = file_id_128(dir)?;
    let exe_id = file_id_128(exe)?;
    match dll {
        Some(dll) => Some(format!("{dir_id}/{exe_id}/{}", file_id_128(dll)?)),
        None => Some(format!("{dir_id}/{exe_id}")),
    }
}

pub(crate) fn current_file_id(dir: &Path) -> Option<String> {
    let exe = dir.join(super::EXE);
    let dll = dir.join(super::DLL);
    let dll_path = match fs::symlink_metadata(&dll) {
        Ok(m) if m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT == 0 && m.is_file() => Some(dll.as_path()),
        Ok(_) => return None,
        Err(e) if e.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return None,
    };
    bundle_file_id(dir, &exe, dll_path)
}

fn file_id_128(path: &Path) -> Option<String> {
    let f = fs::OpenOptions::new().access_mode(FILE_READ_ATTRIBUTES).custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT).open(path).ok()?;
    let mut info = std::mem::MaybeUninit::<FILE_ID_INFO>::uninit();
    // SAFETY: valid handle; `FILE_ID_INFO` matches `FileIdInfo` and covers 64-bit NTFS and 128-bit ReFS IDs.
    let ok = unsafe { GetFileInformationByHandleEx(f.as_raw_handle(), FileIdInfo, info.as_mut_ptr().cast(), std::mem::size_of::<FILE_ID_INFO>() as u32) };
    if ok == 0 {
        return None;
    }
    // SAFETY: `GetFileInformationByHandleEx` succeeded and wrote a complete `FILE_ID_INFO` into `info`.
    let info = unsafe { info.assume_init() };
    if info.FileId.Identifier == [0u8; 16] {
        return None;
    }
    let hex: String = info.FileId.Identifier.iter().map(|b| format!("{b:02x}")).collect();
    Some(format!("{:016x}:{hex}", info.VolumeSerialNumber))
}

fn hash_file(path: &Path) -> io::Result<(u64, String)> {
    let mut f = fs::OpenOptions::new().read(true).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT).open(path)?;
    let meta = f.metadata()?;
    if meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 || !meta.is_file() {
        return Err(io::Error::other("bundle binary is not a regular file or is a reparse point"));
    }
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    let mut total = 0u64;
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            break;
        }
        total += n as u64;
        hasher.update(&buf[..n]);
    }
    let hex: String = hasher.finalize().iter().map(|b| format!("{b:02x}")).collect();
    Ok((total, hex))
}

/// True only once `pid` has completely exited (its handle table is closed, or the PID no longer exists).
pub(super) fn process_gone(pid: u32) -> bool {
    // SAFETY: queries synchronization state only and closes any returned handle once.
    let h = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, pid) };
    if h.is_null() {
        return io::Error::last_os_error().raw_os_error() == Some(ERROR_INVALID_PARAMETER as i32);
    }
    // SAFETY: `h` is a valid non-null process handle with `PROCESS_SYNCHRONIZE` access returned by `OpenProcess`.
    let done = unsafe { WaitForSingleObject(h, 0) == WAIT_OBJECT_0 };
    // SAFETY: `h` is owned by this function and closed once after waiting.
    unsafe { CloseHandle(h) };
    done
}
