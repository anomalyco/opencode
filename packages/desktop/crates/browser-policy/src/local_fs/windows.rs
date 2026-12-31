#![allow(unsafe_code)]

use std::ffi::OsStr;
use std::fs::OpenOptions;
use std::os::windows::ffi::OsStrExt;
use std::os::windows::fs::OpenOptionsExt;
use std::os::windows::io::AsRawHandle;
use std::path::PathBuf;

use windows_sys::Win32::Foundation::HANDLE;
use windows_sys::Win32::Storage::FileSystem::{
    BY_HANDLE_FILE_INFORMATION, FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_REPARSE_POINT,
    FILE_ATTRIBUTE_TAG_INFO, FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
    FILE_NAME_NORMALIZED, FILE_READ_ATTRIBUTES, FILE_TYPE_DISK, FileAttributeTagInfo,
    GetDriveTypeW, GetFileInformationByHandle, GetFileInformationByHandleEx, GetFileType,
    GetFinalPathNameByHandleW, QueryDosDeviceW, VOLUME_NAME_DOS,
};
use windows_sys::Win32::System::IO::DeviceIoControl;
use windows_sys::Win32::System::Ioctl::FSCTL_GET_REPARSE_POINT;

use super::{LocalPathError, VerifiedLocalPath};
use crate::local_path::{is_allowed_local_reparse_tag, is_unc_or_device_path, safe_local_reveal_path};

const DRIVE_REMOVABLE: u32 = 2;
const DRIVE_FIXED: u32 = 3;
const DRIVE_REMOTE: u32 = 4;
const MAX_SUBST_DEPTH: u8 = 4;
const MAX_ROOT_ALIAS_HOPS: u8 = 8;
const MAX_SYMLINK_HOPS: u8 = 40;
const IO_REPARSE_TAG_MOUNT_POINT: u32 = 0xA000_0003;
const IO_REPARSE_TAG_SYMLINK: u32 = 0xA000_000C;
const SYMLINK_FLAG_RELATIVE: u32 = 0x0000_0001;
const MAX_REPARSE_BUFFER: usize = 16_384;

fn wide_nul(s: &str) -> Vec<u16> {
    OsStr::new(s).encode_wide().chain([0]).collect()
}

fn query_dos_device(drive_letter: char) -> Option<String> {
    let dev = wide_nul(&format!("{drive_letter}:"));
    let mut buf = vec![0u16; 4096];
    // SAFETY: `dev` is NUL-terminated UTF-16 and `buf` has capacity `buf.len()`.
    let len = unsafe { QueryDosDeviceW(dev.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    if len == 0 || len > buf.len() {
        return None;
    }
    let end = buf[..len].iter().position(|&u| u == 0).unwrap_or(len);
    String::from_utf16(&buf[..end]).ok()
}

fn is_network_nt_device(target: &str) -> bool {
    let lower = target.to_ascii_lowercase();
    lower.starts_with(r"\??\unc\")
        || lower.starts_with(r"\device\mup")
        || lower.starts_with(r"\device\lanmanredirector")
        || lower.starts_with(r"\device\webdavredirector")
        || lower.starts_with(r"\device\rdpdr")
        || lower.starts_with(r"\device\hgfs")
        || lower.starts_with(r"\device\vboxminirdr")
        || lower.starts_with(r"\device\vmci")
}

/// Checks `QueryDosDeviceW("X:")` BEFORE `GetDriveTypeW("X:\\") == DRIVE_FIXED` so a `subst`
/// drive targeting `\\server\share` (or targeting a local junction to UNC) is rejected without
/// ever initiating an SMB/WebDAV handshake.
pub(super) fn is_safe_fixed_drive(path: &str, depth: u8) -> bool {
    if depth >= MAX_SUBST_DEPTH {
        return false;
    }
    let b = path.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b[2] != b'\\' && b[2] != b'/') {
        return false;
    }
    let letter = (b[0] as char).to_ascii_uppercase();
    let Some(nt_target) = query_dos_device(letter) else {
        return false;
    };
    if nt_target.is_empty() || is_network_nt_device(&nt_target) {
        return false;
    }
    // `subst X: C:\dir` reports `\??\C:\dir`. Verify the underlying target recursively so
    // `subst X: C:\junction_to_unc` is refused before touching anything on `X:`.
    if let Some(subst_target) = nt_target.strip_prefix(r"\??\") {
        if safe_local_reveal_path(subst_target).is_none() {
            return false;
        }
        return verify_path(subst_target, depth + 1).is_ok_and(|v| v.is_dir);
    }
    let root = wide_nul(&format!("{letter}:\\"));
    // SAFETY: `root` is a valid NUL-terminated UTF-16 drive root string.
    unsafe { GetDriveTypeW(root.as_ptr()) == DRIVE_FIXED }
}

fn final_dos_path(handle: HANDLE) -> Option<String> {
    let mut buf = vec![0u16; 32_768];
    let flags = FILE_NAME_NORMALIZED | VOLUME_NAME_DOS;
    // SAFETY: `handle` is an open Win32 file handle and `buf` is valid writable memory.
    let len = unsafe { GetFinalPathNameByHandleW(handle, buf.as_mut_ptr(), buf.len() as u32, flags) } as usize;
    if len == 0 || len >= buf.len() {
        return None;
    }
    let raw = String::from_utf16(&buf[..len]).ok()?;
    let dos = raw.strip_prefix(r"\\?\")?;
    let b = dos.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\' {
        return None;
    }
    Some(dos.to_owned())
}

fn open_raw_no_reparse(path: &std::path::Path) -> Result<(std::fs::File, BY_HANDLE_FILE_INFORMATION, Option<u32>), LocalPathError> {
    let file = OpenOptions::new()
        .access_mode(FILE_READ_ATTRIBUTES)
        .custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT)
        .open(path)
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => LocalPathError::NotFound,
            _ => LocalPathError::UnsafePath,
        })?;
    let handle = file.as_raw_handle() as HANDLE;
    // SAFETY: `handle` is owned by `file` for the duration of these queries.
    if unsafe { GetFileType(handle) } != FILE_TYPE_DISK {
        return Err(LocalPathError::UnsafePath);
    }
    // SAFETY: `BY_HANDLE_FILE_INFORMATION` is a plain Win32 POD struct where zeroed memory is valid.
    let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
    // SAFETY: `handle` is an open Win32 file handle and `info` is valid writable memory.
    if unsafe { GetFileInformationByHandle(handle, &mut info) } == 0 {
        return Err(LocalPathError::UnsafePath);
    }
    let reparse_tag = if (info.dwFileAttributes & FILE_ATTRIBUTE_REPARSE_POINT) != 0 {
        // SAFETY: `FILE_ATTRIBUTE_TAG_INFO` is a plain Win32 POD struct where zeroed memory is valid.
        let mut tag_info: FILE_ATTRIBUTE_TAG_INFO = unsafe { std::mem::zeroed() };
        // SAFETY: `handle` is an open Win32 file handle and `tag_info` matches `FileAttributeTagInfo`.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                handle,
                FileAttributeTagInfo,
                (&raw mut tag_info).cast(),
                std::mem::size_of::<FILE_ATTRIBUTE_TAG_INFO>() as u32,
            )
        };
        if ok == 0 {
            return Err(LocalPathError::SymlinkOrReparse);
        }
        Some(tag_info.ReparseTag)
    } else {
        None
    };
    Ok((file, info, reparse_tag))
}

fn open_no_reparse(path: &std::path::Path) -> Result<(std::fs::File, BY_HANDLE_FILE_INFORMATION), LocalPathError> {
    let (file, info, tag) = open_raw_no_reparse(path)?;
    if let Some(tag) = tag
        && !is_allowed_local_reparse_tag(tag)
    {
        return Err(LocalPathError::SymlinkOrReparse);
    }
    Ok((file, info))
}

/// Reads the NTFS symlink or mount-point/junction substitute target directly from the open
/// `FILE_FLAG_OPEN_REPARSE_POINT` handle via `FSCTL_GET_REPARSE_POINT` (pure local NTFS metadata;
/// never traverses the target or initiates SMB/network traffic).
fn read_reparse_target(handle: HANDLE, expected_tag: u32) -> Option<(String, bool)> {
    if expected_tag != IO_REPARSE_TAG_MOUNT_POINT && expected_tag != IO_REPARSE_TAG_SYMLINK {
        return None;
    }
    let mut buf = vec![0u8; MAX_REPARSE_BUFFER];
    let mut returned = 0u32;
    // SAFETY: `handle` is open on the local reparse point and `buf` is valid writable memory.
    let ok = unsafe {
        DeviceIoControl(
            handle,
            FSCTL_GET_REPARSE_POINT,
            std::ptr::null(),
            0,
            buf.as_mut_ptr().cast(),
            buf.len() as u32,
            &raw mut returned,
            std::ptr::null_mut(),
        )
    };
    let len = returned as usize;
    if ok == 0 || len < 16 || len > buf.len() {
        return None;
    }
    let tag = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
    if tag != expected_tag {
        return None;
    }
    let sub_off = u16::from_le_bytes([buf[8], buf[9]]) as usize;
    let sub_len = u16::from_le_bytes([buf[10], buf[11]]) as usize;
    let (base, relative) = if tag == IO_REPARSE_TAG_SYMLINK {
        if len < 20 {
            return None;
        }
        let flags = u32::from_le_bytes([buf[16], buf[17], buf[18], buf[19]]);
        (20usize, (flags & SYMLINK_FLAG_RELATIVE) != 0)
    } else {
        (16usize, false)
    };
    let start = base.checked_add(sub_off)?;
    let end = start.checked_add(sub_len)?;
    if sub_len == 0 || sub_len % 2 != 0 || end > len {
        return None;
    }
    let wide: Vec<u16> = buf[start..end]
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Some((String::from_utf16(&wide).ok()?, relative))
}

fn resolve_reparse_hop(parent_dir: &str, target: &str, relative: bool, rest: &[&str]) -> Option<String> {
    let resolved_base = if relative {
        if target.starts_with(['\\', '/']) || target.contains(':') {
            return None;
        }
        let parent_fwd = parent_dir.replace('\\', "/");
        if parent_fwd.len() < 3 || !parent_fwd.as_bytes()[0].is_ascii_alphabetic() || parent_fwd.as_bytes()[1] != b':' {
            return None;
        }
        let drive = &parent_fwd[..2];
        let mut stack: Vec<String> = parent_fwd[2..]
            .split('/')
            .filter(|s| !s.is_empty() && *s != ".")
            .map(str::to_owned)
            .collect();
        for seg in target.replace('\\', "/").split('/') {
            match seg {
                "" | "." => {}
                ".." => {
                    stack.pop()?;
                }
                s => stack.push(s.to_owned()),
            }
        }
        if stack.is_empty() {
            format!("{drive}/")
        } else {
            format!("{drive}/{}", stack.join("/"))
        }
    } else {
        // Strip `\??\` (NT object prefix used by local NTFS junctions/symlinks such as
        // `\??\D:\repos\proj`). `\??\UNC\...` becomes `UNC\...` and is refused by
        // `safe_local_reveal_path` below without ever contacting SMB.
        let stripped = target.strip_prefix(r"\??\").unwrap_or(target);
        stripped.replace('\\', "/")
    };
    let mut full = resolved_base.trim_end_matches('/').to_owned();
    for seg in rest {
        full.push('/');
        full.push_str(seg);
    }
    if full.len() == 2 && full.as_bytes()[1] == b':' {
        full.push('/');
    }
    safe_local_reveal_path(&full)
}

/// Resolves a local workspace root directory once up front: allows a symlink/junction alias whose
/// NTFS target stays on a verified local fixed drive (common in `subst`-free dev setups), while
/// refusing UNC/network/mapped-drive/volume-GUID targets BEFORE following them.
fn walk_path(clean: &str, depth: u8, alias_hops: Option<u8>) -> Result<VerifiedLocalPath, LocalPathError> {
    if alias_hops.is_some_and(|h| h >= MAX_ROOT_ALIAS_HOPS) {
        return Err(LocalPathError::SymlinkOrReparse);
    }
    let native = clean.replace('/', "\\");
    if !is_safe_fixed_drive(&native, depth) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let drive = format!("{}:\\", native.as_bytes()[0].to_ascii_uppercase() as char);
    let segs: Vec<&str> = native[3..].split('\\').filter(|s| !s.is_empty() && *s != ".").collect();
    let mut cur = PathBuf::from(&drive);
    if segs.is_empty() {
        let (file, info) = open_no_reparse(&cur)?;
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return Err(LocalPathError::UnsafePath);
        }
        let final_path = final_dos_path(file.as_raw_handle() as HANDLE).ok_or(LocalPathError::NonLocalDrive)?;
        return Ok(VerifiedLocalPath { path: final_path, is_dir: true, is_file: false });
    }
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return Err(LocalPathError::UnsafePath);
        }
        let parent_str = alias_hops.is_some().then(|| cur.to_string_lossy().into_owned());
        cur.push(seg);
        let (file, info, tag) = open_raw_no_reparse(&cur)?;
        if let Some(tag) = tag
            && !is_allowed_local_reparse_tag(tag)
        {
            let Some(hops) = alias_hops else {
                return Err(LocalPathError::SymlinkOrReparse);
            };
            let (target, relative) = read_reparse_target(file.as_raw_handle() as HANDLE, tag)
                .ok_or(LocalPathError::SymlinkOrReparse)?;
            let next_clean = resolve_reparse_hop(parent_str.as_deref().unwrap_or(""), &target, relative, &segs[idx + 1..])
                .ok_or(LocalPathError::NonLocalDrive)?;
            return walk_path(&next_clean, 0, Some(hops + 1));
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_last = idx + 1 == segs.len();
        if alias_hops.is_some() {
            if !is_dir {
                return Err(LocalPathError::UnsafePath);
            }
        } else if !is_last && !is_dir {
            return Err(LocalPathError::NotFound);
        }
        if is_last {
            let final_path = final_dos_path(file.as_raw_handle() as HANDLE).ok_or(LocalPathError::NonLocalDrive)?;
            return Ok(VerifiedLocalPath { path: final_path, is_dir, is_file: !is_dir });
        }
    }
    Err(LocalPathError::UnsafePath)
}

pub(super) fn resolve_root(clean: &str, hops: u8) -> Result<VerifiedLocalPath, LocalPathError> {
    walk_path(clean, 0, Some(hops))
}

pub(super) fn verify_path(clean: &str, depth: u8) -> Result<VerifiedLocalPath, LocalPathError> {
    walk_path(clean, depth, None)
}

/// Checks `QueryDosDeviceW("X:")` BEFORE `GetDriveTypeW("X:\\")` so a `subst` drive targeting
/// `\\server\share`, `\Device\LanmanRedirector`, `\Device\Mup`, or a local junction to UNC is
/// rejected without initiating network traffic. Accepts local `DRIVE_FIXED` and `DRIVE_REMOVABLE`
/// drives while explicitly rejecting `DRIVE_REMOTE` and other drive types.
fn is_safe_local_media_drive(path: &str, depth: u8) -> bool {
    if depth >= MAX_SUBST_DEPTH {
        return false;
    }
    let b = path.as_bytes();
    if b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || (b[2] != b'\\' && b[2] != b'/') {
        return false;
    }
    let letter = (b[0] as char).to_ascii_uppercase();
    let Some(nt_target) = query_dos_device(letter) else {
        return false;
    };
    if nt_target.is_empty() || is_network_nt_device(&nt_target) {
        return false;
    }
    if let Some(subst_target) = nt_target.strip_prefix(r"\??\") {
        let Some(clean_subst) = safe_local_reveal_path(subst_target) else {
            return false;
        };
        return verify_local_media_dir(&clean_subst, depth + 1);
    }
    let root = wide_nul(&format!("{letter}:\\"));
    // SAFETY: `root` is a valid NUL-terminated UTF-16 drive root string.
    let drive_type = unsafe { GetDriveTypeW(root.as_ptr()) };
    if drive_type == DRIVE_REMOTE {
        return false;
    }
    matches!(drive_type, DRIVE_FIXED | DRIVE_REMOVABLE)
}

fn verify_local_media_dir(clean: &str, depth: u8) -> bool {
    let native = clean.replace('/', "\\");
    if !is_safe_local_media_drive(&native, depth) {
        return false;
    }
    let drive = format!("{}:\\", native.as_bytes()[0].to_ascii_uppercase() as char);
    let segs: Vec<&str> = native[3..].split('\\').filter(|s| !s.is_empty() && *s != ".").collect();
    let mut cur = PathBuf::from(&drive);
    let Ok((root_file, root_info)) = open_no_reparse(&cur) else {
        return false;
    };
    if (root_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return false;
    }
    let mut held_ancestors = vec![root_file];
    for seg in segs {
        if seg == ".." {
            return false;
        }
        cur.push(seg);
        let Ok((file, info)) = open_no_reparse(&cur) else {
            return false;
        };
        if (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
            return false;
        }
        held_ancestors.push(file);
    }
    true
}

fn path_starts_with_dos_parent(child: &str, parent: &str) -> bool {
    let p = parent.trim_end_matches('\\');
    child.len() > p.len()
        && child.as_bytes()[p.len()] == b'\\'
        && child.as_bytes()[..p.len()].eq_ignore_ascii_case(p.as_bytes())
}

/// Media-only component-wise local regular-file walk on Windows: verifies `QueryDosDeviceW` and
/// `GetDriveTypeW` (`DRIVE_FIXED` / `DRIVE_REMOVABLE`, rejecting `DRIVE_REMOTE` and network
/// redirectors / `subst`-to-UNC) BEFORE touching any drive letter or resolved target, holds open
/// parent handles from the volume root with `FILE_FLAG_OPEN_REPARSE_POINT`, rejects non-disk
/// handles (`GetFileType != FILE_TYPE_DISK`) and directories, and follows local NTFS symlinks and
/// junctions up to [`MAX_SYMLINK_HOPS`] (40) hops cleanly.
fn walk_regular_file(clean: &str, depth: u8, hops: u8) -> Result<VerifiedLocalPath, LocalPathError> {
    if hops > MAX_SYMLINK_HOPS {
        return Err(LocalPathError::TooManySymlinks);
    }
    let native = clean.replace('/', "\\");
    if !is_safe_local_media_drive(&native, depth) {
        return Err(LocalPathError::NonLocalDrive);
    }
    let drive = format!("{}:\\", native.as_bytes()[0].to_ascii_uppercase() as char);
    let segs: Vec<&str> = native[3..].split('\\').filter(|s| !s.is_empty() && *s != ".").collect();
    if segs.is_empty() {
        return Err(LocalPathError::NotRegularFile);
    }
    let mut cur = PathBuf::from(&drive);
    let (root_file, root_info) = open_no_reparse(&cur)?;
    if (root_info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) == 0 {
        return Err(LocalPathError::UnsafePath);
    }
    let mut parent_final =
        final_dos_path(root_file.as_raw_handle() as HANDLE).ok_or(LocalPathError::NonLocalDrive)?;
    let mut held_ancestors = vec![root_file];
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return Err(LocalPathError::UnsafePath);
        }
        let parent_str = cur.to_string_lossy().into_owned();
        cur.push(seg);
        let (file, info, tag) = open_raw_no_reparse(&cur)?;
        if let Some(tag) = tag
            && !is_allowed_local_reparse_tag(tag)
        {
            let (link_target, relative) = read_reparse_target(file.as_raw_handle() as HANDLE, tag)
                .ok_or(LocalPathError::SymlinkOrReparse)?;
            let next_clean = resolve_reparse_hop(&parent_str, &link_target, relative, &segs[idx + 1..])
                .ok_or(LocalPathError::NonLocalDrive)?;
            drop(file);
            drop(held_ancestors);
            return walk_regular_file(&next_clean, 0, hops + 1);
        }
        let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
        let is_last = idx + 1 == segs.len();
        let final_path =
            final_dos_path(file.as_raw_handle() as HANDLE).ok_or(LocalPathError::NonLocalDrive)?;
        if !path_starts_with_dos_parent(&final_path, &parent_final) {
            return Err(LocalPathError::NonLocalDrive);
        }
        if !final_path.as_bytes()[0].eq_ignore_ascii_case(&native.as_bytes()[0])
            && !is_safe_local_media_drive(&final_path, depth + 1)
        {
            return Err(LocalPathError::NonLocalDrive);
        }
        if !is_last {
            if !is_dir {
                return Err(LocalPathError::NotFound);
            }
            parent_final = final_path;
            held_ancestors.push(file);
            continue;
        }
        if is_dir {
            return Err(LocalPathError::NotRegularFile);
        }
        return Ok(VerifiedLocalPath { path: final_path, is_dir: false, is_file: true });
    }
    Err(LocalPathError::UnsafePath)
}

pub(super) fn verify_regular_file(clean: &str) -> Result<VerifiedLocalPath, LocalPathError> {
    walk_regular_file(clean, 0, 0)
}

fn path_is_inside_win_root(candidate_lower: &str, root_lower: &str) -> bool {
    candidate_lower.starts_with(root_lower)
        && candidate_lower.as_bytes().get(root_lower.len()) == Some(&b'/')
}

pub(super) fn verify_regular_file_within_root(
    clean_target: &str,
    clean_root: &str,
) -> Result<VerifiedLocalPath, LocalPathError> {
    let verified_root = verify_path(clean_root, 0)?;
    if !verified_root.is_dir {
        return Err(LocalPathError::UnsafePath);
    }
    let root_lower = verified_root.path.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
    let raw_root_lower = clean_root.replace('\\', "/").trim_end_matches('/').to_ascii_lowercase();
    let target_lower = clean_target.replace('\\', "/").to_ascii_lowercase();
    if !path_is_inside_win_root(&target_lower, &root_lower)
        && !path_is_inside_win_root(&target_lower, &raw_root_lower)
    {
        return Err(LocalPathError::OutsideRoot);
    }
    let verified = verify_regular_file(clean_target)?;
    let final_lower = verified.path.replace('\\', "/").to_ascii_lowercase();
    if !path_is_inside_win_root(&final_lower, &root_lower) {
        return Err(LocalPathError::OutsideRoot);
    }
    Ok(verified)
}

/// Strictly non-alias containment walk: `root` must already be a physical non-reparse root
/// (callers supporting symlinked workspaces resolve and pin `root` once up front via
/// `resolve_local_workspace_root_status`).
pub(super) fn verify_within_root(target_lex: &str, root: &str, require_existing_leaf: bool) -> Option<String> {
    let verified_root = verify_path(&safe_local_reveal_path(root)?, 0).ok()?;
    if !verified_root.is_dir {
        return None;
    }
    let root_fwd = verified_root.path.replace('\\', "/").trim_end_matches('/').to_owned();
    let raw_root_fwd = root.replace('\\', "/").trim_end_matches('/').to_owned();
    let target_clean = safe_local_reveal_path(target_lex)?;
    let target_fwd = target_clean.replace('\\', "/");
    let root_lower = root_fwd.to_ascii_lowercase();
    let raw_root_lower = raw_root_fwd.to_ascii_lowercase();
    let target_lower = target_fwd.to_ascii_lowercase();
    let strip_prefix = |prefix: &str| -> Option<&str> {
        if target_lower == prefix {
            Some("")
        } else if target_lower.starts_with(prefix) && target_fwd.as_bytes().get(prefix.len()) == Some(&b'/') {
            Some(&target_fwd[prefix.len() + 1..])
        } else {
            None
        }
    };
    let rel = strip_prefix(&root_lower).or_else(|| strip_prefix(&raw_root_lower))?;
    if rel.is_empty() {
        return (!require_existing_leaf).then_some(verified_root.path);
    }
    let segs: Vec<&str> = rel.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
    let mut cur = PathBuf::from(&verified_root.path);
    for (idx, seg) in segs.iter().enumerate() {
        if *seg == ".." {
            return None;
        }
        cur.push(seg);
        match open_no_reparse(&cur) {
            Ok((file, info)) => {
                let is_dir = (info.dwFileAttributes & FILE_ATTRIBUTE_DIRECTORY) != 0;
                let is_last = idx + 1 == segs.len();
                if !is_last && !is_dir {
                    return None;
                }
                let final_path = final_dos_path(file.as_raw_handle() as HANDLE)?;
                let final_lower = final_path.replace('\\', "/").to_ascii_lowercase();
                if !final_lower.starts_with(&root_lower)
                    || final_lower.as_bytes().get(root_lower.len()) != Some(&b'/')
                {
                    return None;
                }
                if is_last {
                    if require_existing_leaf && is_dir {
                        return None;
                    }
                    return Some(final_path);
                }
            }
            Err(LocalPathError::NotFound) if !require_existing_leaf => {
                // Every existing ancestor under `root` is verified non-reparse; a not-yet-
                // created leaf cannot traverse a junction or escape `root`.
                return Some(cur.to_string_lossy().into_owned());
            }
            Err(_) => return None,
        }
    }
    None
}

const CLSID_EXECUTE_FOLDER: &str = "{11dbb47c-a525-400b-9e80-a54615a090c0}";
const MAX_REG_STRING_BYTES: u32 = 65_536;

/// Selects `path` in File Explorer via binary PIDL (`SHOpenFolderAndSelectItems`) using
/// `(parent_pidl, 1, &child_pidl, 0)` so `.zip`, `.cab`, `.search-ms`, `dir.{CLSID}`, `.lnk`,
/// `.url`, executables, and directories are ALWAYS selected in their parent folder rather than
/// executed or opened into a shell namespace container. Third-party handlers that omit
/// `IShellWindows` (e.g. XYplorer) still open the folder via `ShellExecuteExW` before the call
/// times out waiting for `explorer.exe`; accept allowlisted selection failures only when an installed
/// non-Explorer folder handler is registered under `HKCR` (avoiding duplicate windows).
pub(super) fn shell_select(path: &str) -> bool {
    use windows_sys::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};
    use windows_sys::Win32::UI::Shell::Common::ITEMIDLIST;
    use windows_sys::Win32::UI::Shell::{
        ILClone, ILCreateFromPathW, ILFindLastID, ILFree, ILRemoveLastID, SHOpenFolderAndSelectItems,
    };
    let wide = wide_nul(path);
    // SAFETY: COM apartment balanced with `CoUninitialize`, valid NUL-terminated UTF-16 path,
    // and all allocated PIDLs freed before returning.
    let (hr, select_hr, used_parent) = unsafe {
        let hr = CoInitializeEx(std::ptr::null(), COINIT_APARTMENTTHREADED as u32);
        let full = ILCreateFromPathW(wide.as_ptr());
        if full.is_null() {
            if hr >= 0 { CoUninitialize(); }
            return false;
        }
        let parent = ILClone(full);
        let res = if !parent.is_null() && ILRemoveLastID(parent) != 0 {
            let items: [*const ITEMIDLIST; 1] = [ILFindLastID(full)];
            (SHOpenFolderAndSelectItems(parent, 1, items.as_ptr(), 0), true)
        } else {
            (SHOpenFolderAndSelectItems(full, 0, std::ptr::null(), 0), false)
        };
        if !parent.is_null() { ILFree(parent); }
        ILFree(full);
        if hr >= 0 { CoUninitialize(); }
        (hr, res.0, res.1)
    };
    if select_hr >= 0 {
        return true;
    }
    if hr < 0 || !is_postlaunch_selection_error(select_hr) {
        return false;
    }
    folder_shell_class(path, used_parent).is_some_and(has_installed_non_explorer_folder_handler)
}

/// Allows only confirmed post-launch `IShellWindows` wait/selection failure HRESULTs;
/// `ERROR_BAD_EXE_FORMAT`, `ERROR_NO_ASSOCIATION`, `REGDB_E_CLASSNOTREG`, `E_ACCESSDENIED`,
/// `ERROR_CANCELLED`, `ERROR_ELEVATION_REQUIRED`, `E_INVALIDARG`, etc. all remain rejected.
fn is_postlaunch_selection_error(hr: i32) -> bool {
    matches!(
        hr as u32,
        0x8007_0002 // HRESULT_FROM_WIN32(ERROR_FILE_NOT_FOUND): window not found in IShellWindows
            | 0x8007_05B4 // HRESULT_FROM_WIN32(ERROR_TIMEOUT): timed out waiting for explorer window
            | 0x8000_4005 // E_FAIL: generic post-launch shell selection failure
            | 0x8000_4002 // E_NOINTERFACE: handler lacks IShellBrowser / IShellView
            | 0x8000_4001 // E_NOTIMPL: handler does not implement item selection
    )
}

fn folder_shell_class(path: &str, used_parent: bool) -> Option<&'static str> {
    let b = path.as_bytes();
    if is_unc_or_device_path(path) || b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':'
        || (b[2] != b'\\' && b[2] != b'/')
    {
        return None;
    }
    match (used_parent, path[3..].split(['\\', '/']).filter(|s| !s.is_empty()).take(2).count()) {
        (true, 0) => None,
        (true, 1) | (false, 0) => Some("Drive"),
        _ => Some("Directory"),
    }
}

fn has_installed_non_explorer_folder_handler(primary_class: &str) -> bool {
    check_shell_class(primary_class)
        .unwrap_or_else(|| primary_class != "Folder" && check_shell_class("Folder").unwrap_or(false))
}

fn push_verb<'a>(verbs: &mut Vec<&'a str>, v: &'a str) {
    if !v.is_empty() && !v.eq_ignore_ascii_case("none") && !v.contains(['\\', '/', '\0'])
        && !verbs.iter().any(|s| s.eq_ignore_ascii_case(v))
    {
        verbs.push(v);
    }
}

fn check_shell_class(class: &str) -> Option<bool> {
    let default_verbs = reg_get_string(&format!("{class}\\shell"), None);
    let mut verbs: Vec<&str> = Vec::new();
    if let Some(raw) = &default_verbs {
        for part in raw.split(',') { push_verb(&mut verbs, part.trim()); }
    }
    push_verb(&mut verbs, "open");
    if class == "Folder" { push_verb(&mut verbs, "explore"); }
    verbs.into_iter().find_map(|verb| check_shell_verb(class, verb))
}

fn is_valid_guid(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 38 && b[0] == b'{' && b[37] == b'}'
        && b.iter().enumerate().skip(1).take(36).all(|(i, &c)| {
            if matches!(i, 9 | 14 | 19 | 24) { c == b'-' } else { c.is_ascii_hexdigit() }
        })
}

fn check_shell_verb(class: &str, verb: &str) -> Option<bool> {
    let key = format!("{class}\\shell\\{verb}\\command");
    if let Some(clsid) = reg_get_string(&key, Some("DelegateExecute")) && !clsid.trim().is_empty() {
        let id = clsid.trim();
        let valid = !id.eq_ignore_ascii_case(CLSID_EXECUTE_FOLDER) && is_valid_guid(id);
        return Some(valid && (reg_key_exists(&format!("CLSID\\{id}\\InProcServer32"))
            || reg_key_exists(&format!("CLSID\\{id}\\LocalServer32"))));
    }
    let cmd = reg_get_string(&key, None)?;
    let trimmed = cmd.trim();
    (!trimmed.is_empty()).then(|| is_installed_non_explorer_command(trimmed))
}

fn is_explorer_name(path: &str) -> bool {
    let base = path.rsplit(['\\', '/']).next().unwrap_or(path);
    base.is_empty() || base.eq_ignore_ascii_case("explorer.exe") || base.eq_ignore_ascii_case("explorer")
}

fn is_installed_non_explorer_command(cmd: &str) -> bool {
    let Some(exe) = extract_command_exe(cmd) else { return false };
    if is_explorer_name(exe) {
        return false;
    }
    // Reuse the component-wise regular-file walk (`safe_local_reveal_path` + `walk_regular_file`):
    // holds `FILE_FLAG_OPEN_REPARSE_POINT` ancestor handles, blocks UNC/device/network/
    // `subst`-to-UNC and unknown reparse tags (e.g. `WindowsApps` `APPEXECLINK`), allows
    // `DRIVE_FIXED | DRIVE_REMOVABLE`, and re-verifies any local NTFS symlink/junction target via
    // `FSCTL_GET_REPARSE_POINT` without OS traversal.
    super::verify_local_regular_file(exe).is_ok_and(|v| v.is_file && !is_explorer_name(&v.path))
}

fn extract_command_exe(cmd: &str) -> Option<&str> {
    if let Some(rest) = cmd.strip_prefix('"') {
        let exe = rest[..rest.find('"')?].trim();
        return (!exe.is_empty()).then_some(exe);
    }
    let is_exec = |p: &str| {
        let b = p.as_bytes();
        b.len() > 4 && (b[b.len() - 4..].eq_ignore_ascii_case(b".exe")
            || b[b.len() - 4..].eq_ignore_ascii_case(b".com"))
    };
    cmd.char_indices()
        .find_map(|(i, c)| (c.is_whitespace() && i > 0 && is_exec(&cmd[..i])).then_some(&cmd[..i]))
        .or_else(|| is_exec(cmd).then_some(cmd))
        .or_else(|| cmd.split_whitespace().next())
}

fn reg_get_string(subkey: &str, value: Option<&str>) -> Option<String> {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY_CLASSES_ROOT, RRF_RT_REG_SZ, RegGetValueW};
    let subkey_w = wide_nul(subkey);
    let value_w = value.map(wide_nul);
    let val_ptr = value_w.as_ref().map_or(std::ptr::null(), Vec::as_ptr);
    let mut bytes: u32 = 0;
    // Pass `RRF_RT_REG_SZ` without `RRF_RT_REG_EXPAND_SZ` so Win32 accepts and auto-expands both
    // `REG_SZ` and `REG_EXPAND_SZ` without returning `ERROR_INVALID_PARAMETER`.
    // SAFETY: NUL-terminated UTF-16 key/value names; null `pvData` queries required byte length.
    let st = unsafe {
        RegGetValueW(HKEY_CLASSES_ROOT, subkey_w.as_ptr(), val_ptr, RRF_RT_REG_SZ, std::ptr::null_mut(), std::ptr::null_mut(), &raw mut bytes)
    };
    if st != ERROR_SUCCESS || !(2..=MAX_REG_STRING_BYTES).contains(&bytes) {
        return None;
    }
    let mut buf = vec![0u16; (bytes as usize).div_ceil(2)];
    let mut out_bytes = (buf.len() * 2) as u32;
    // SAFETY: `buf` is writable and holds `out_bytes` bytes (even, `>= bytes`).
    let st = unsafe {
        RegGetValueW(HKEY_CLASSES_ROOT, subkey_w.as_ptr(), val_ptr, RRF_RT_REG_SZ, std::ptr::null_mut(), buf.as_mut_ptr().cast(), &raw mut out_bytes)
    };
    if st != ERROR_SUCCESS || out_bytes < 2 {
        return None;
    }
    let mut decoded = String::from_utf16_lossy(&buf[..((out_bytes as usize) / 2).min(buf.len())]);
    while decoded.ends_with('\0') { decoded.pop(); }
    Some(decoded)
}

fn reg_key_exists(subkey: &str) -> bool {
    use windows_sys::Win32::Foundation::ERROR_SUCCESS;
    use windows_sys::Win32::System::Registry::{HKEY, HKEY_CLASSES_ROOT, KEY_QUERY_VALUE, RegCloseKey, RegOpenKeyExW};
    let subkey_w = wide_nul(subkey);
    let mut handle: HKEY = std::ptr::null_mut();
    // SAFETY: `subkey_w` is NUL-terminated UTF-16; any opened `handle` is closed before returning.
    unsafe {
        if RegOpenKeyExW(HKEY_CLASSES_ROOT, subkey_w.as_ptr(), 0, KEY_QUERY_VALUE, &raw mut handle) != ERROR_SUCCESS {
            return false;
        }
        let _ = RegCloseKey(handle);
        true
    }
}
