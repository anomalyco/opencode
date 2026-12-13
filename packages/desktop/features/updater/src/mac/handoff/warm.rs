//! Best-effort `F_RDADVISE` page-cache prefetch for macOS update handoff.
//!
//! Runs on a detached thread started before `kqueue` waits on the exiting PID so disk reads
//! overlap 100% with `on_quit` and `storage::close()`. Parses the staged Mach-O executable's
//! 64-bit header on disk to advise both `__TEXT` (first `32 MiB`, packed by `startup-order.txt`)
//! and `__DATA_CONST` (the whole segment, typically `6–8 MiB`), plus any
//! `libopencode_layer_*.dylib`, eager bundle fonts, and the profile's SQLite/WAL/handoff files,
//! capped at `64 MiB` total.

#![allow(unsafe_code)]

use std::io::Read as _;
use std::os::fd::AsRawFd as _;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::Instant;

use super::now_realtime_us;

const MAX_PREFETCH_BYTES: usize = 64 * 1024 * 1024;
const MAIN_EXE_PREFETCH_BYTES: usize = 32 * 1024 * 1024;
const RDADVISE_CHUNK: usize = 2 * 1024 * 1024;
const MH_MAGIC_64: u32 = 0xfeed_facf;
const MAX_LOAD_COMMANDS_BYTES: usize = 256 * 1024;

/// 64-bit Mach-O header (`struct mach_header_64` from `<mach-o/loader.h>`), defined locally
/// because `libc::mach_header_64` is deprecated and `mach2` omits the 64-bit header struct.
#[repr(C)]
#[derive(Clone, Copy)]
struct MachHeader64 {
    magic: u32,
    _cputype: i32,
    _cpusubtype: i32,
    _filetype: u32,
    ncmds: u32,
    sizeofcmds: u32,
    _flags: u32,
    _reserved: u32,
}

pub(super) type WarmDone = Arc<Mutex<Option<(u64, u64, usize, usize)>>>;

pub(super) fn is_disabled() -> bool {
    std::env::var_os("OPENCODE_RUNE_IMAGE_PAGES")
        .is_some_and(|v| v == "off" || v == "helper-off")
}

/// Spawns the background page-cache prefetcher for the staged bundle and profile SQLite files.
/// Swap and relaunch never wait on it.
pub(super) fn spawn_page_cache_warm(
    staged: PathBuf,
    exe_rel: PathBuf,
    data_dir: Option<PathBuf>,
    started_mono: Instant,
) -> WarmDone {
    let slot: WarmDone = Arc::new(Mutex::new(None));
    if is_disabled() {
        return slot;
    }
    let done = slot.clone();
    std::thread::Builder::new()
        .name("update-warm".into())
        .spawn(move || {
            let mut remaining = MAX_PREFETCH_BYTES;
            let mut files = 0usize;

            rdadvise_macho(&staged.join(&exe_rel), MAIN_EXE_PREFETCH_BYTES, &mut remaining, &mut files);

            let frameworks = staged.join("Contents/Frameworks");
            for path in sorted_matching_files(&frameworks, "libopencode_layer_", ".dylib") {
                rdadvise_file(&path, remaining, &mut remaining, &mut files);
            }

            let fonts = staged.join("Contents/Resources/fonts");
            for name in [
                "InterVariable.ttf",
                "OpenMono-Regular.ttf",
                "OpenMono-Bold.ttf",
                "OpenMono-Italic.ttf",
            ] {
                rdadvise_file(&fonts.join(name), remaining, &mut remaining, &mut files);
            }

            if let Some(dir) = data_dir {
                for name in [
                    "opencode.sqlite",
                    "opencode.sqlite-wal",
                    "opencode.sqlite-shm",
                    "opencode.sqlite-boot",
                    "opencode.sqlite-handoff",
                ] {
                    rdadvise_file(&dir.join(name), remaining, &mut remaining, &mut files);
                }
            }

            let wall_us = now_realtime_us();
            let delta_us = started_mono.elapsed().as_micros() as u64;
            let warmed_bytes = MAX_PREFETCH_BYTES.saturating_sub(remaining);
            if let Ok(mut guard) = done.lock() {
                *guard = Some((wall_us, delta_us, warmed_bytes, files));
            }
        })
        .ok();
    slot
}

fn sorted_matching_files(dir: &Path, prefix: &str, suffix: &str) -> Vec<PathBuf> {
    let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
    let mut paths: Vec<PathBuf> = entries
        .flatten()
        .filter(|e| {
            e.file_type().is_ok_and(|t| t.is_file())
                && e.file_name().to_str().is_some_and(|n| n.starts_with(prefix) && n.ends_with(suffix))
        })
        .map(|e| e.path())
        .collect();
    paths.sort();
    paths
}

fn seg_name(raw: &[libc::c_char; 16]) -> &[u8] {
    // SAFETY: `c_char` and `u8` have identical size and alignment (1), and all bit patterns are valid.
    let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), raw.len()) };
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..len]
}

fn parse_macho_segments(file: &mut std::fs::File) -> Option<(Option<(u64, u64)>, Option<(u64, u64)>)> {
    let mut hdr_bytes = [0u8; size_of::<MachHeader64>()];
    file.read_exact(&mut hdr_bytes).ok()?;
    // SAFETY: `hdr_bytes` has the exact byte length of `MachHeader64`, a plain integer C struct.
    let hdr = unsafe { hdr_bytes.as_ptr().cast::<MachHeader64>().read_unaligned() };
    if hdr.magic != MH_MAGIC_64 {
        return None;
    }
    let sizeofcmds = hdr.sizeofcmds as usize;
    if sizeofcmds == 0 || sizeofcmds > MAX_LOAD_COMMANDS_BYTES {
        return None;
    }
    let mut cmd_buf = vec![0u8; sizeofcmds];
    file.read_exact(&mut cmd_buf).ok()?;

    let mut off = 0usize;
    let mut text = None;
    let mut data_const = None;
    for _ in 0..hdr.ncmds {
        if off.checked_add(size_of::<libc::load_command>()).is_none_or(|end| end > cmd_buf.len()) {
            break;
        }
        // SAFETY: bounds checked above against `cmd_buf.len()`.
        let lc = unsafe { cmd_buf.as_ptr().add(off).cast::<libc::load_command>().read_unaligned() };
        let cmdsize = lc.cmdsize as usize;
        if cmdsize < size_of::<libc::load_command>()
            || off.checked_add(cmdsize).is_none_or(|end| end > cmd_buf.len())
        {
            break;
        }
        if lc.cmd == libc::LC_SEGMENT_64 && cmdsize >= size_of::<libc::segment_command_64>() {
            // SAFETY: `cmdsize >= size_of::<segment_command_64>()` and fits inside `cmd_buf`.
            let seg = unsafe {
                cmd_buf.as_ptr().add(off).cast::<libc::segment_command_64>().read_unaligned()
            };
            let name = seg_name(&seg.segname);
            if name == b"__TEXT" && seg.filesize > 0 && text.is_none() {
                text = Some((seg.fileoff, seg.filesize));
            } else if name == b"__DATA_CONST" && seg.filesize > 0 && data_const.is_none() {
                data_const = Some((seg.fileoff, seg.filesize));
            }
        }
        off += cmdsize;
    }
    (text.is_some() || data_const.is_some()).then_some((text, data_const))
}

fn rdadvise_macho(path: &Path, text_cap: usize, remaining: &mut usize, files: &mut usize) {
    if *remaining == 0 || text_cap == 0 {
        return;
    }
    let Ok(mut file) = std::fs::File::open(path) else { return };
    let Ok(meta) = file.metadata() else { return };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let file_len = meta.len();
    let fd = file.as_raw_fd();
    let mut advised_any = false;
    if let Some((text, data_const)) = parse_macho_segments(&mut file) {
        if let Some((off, size)) = text {
            advised_any |= rdadvise_range(fd, file_len, off, size.min(text_cap as u64), remaining);
        }
        if let Some((off, size)) = data_const {
            advised_any |= rdadvise_range(fd, file_len, off, size, remaining);
        }
    } else {
        advised_any |= rdadvise_range(fd, file_len, 0, file_len.min(text_cap as u64), remaining);
    }
    if advised_any {
        *files += 1;
    }
}

fn rdadvise_file(path: &Path, cap: usize, remaining: &mut usize, files: &mut usize) {
    if *remaining == 0 || cap == 0 {
        return;
    }
    let Ok(file) = std::fs::File::open(path) else { return };
    let Ok(meta) = file.metadata() else { return };
    if !meta.is_file() || meta.len() == 0 {
        return;
    }
    let file_len = meta.len();
    if rdadvise_range(file.as_raw_fd(), file_len, 0, file_len.min(cap as u64), remaining) {
        *files += 1;
    }
}

fn rdadvise_range(
    fd: libc::c_int,
    file_len: u64,
    start: u64,
    len: u64,
    remaining: &mut usize,
) -> bool {
    if *remaining == 0 || start >= file_len || len == 0 {
        return false;
    }
    let end = start.saturating_add(len).min(file_len);
    let want = usize::try_from(end.saturating_sub(start)).unwrap_or(usize::MAX).min(*remaining);
    let mut done = 0usize;
    while done < want {
        let count = RDADVISE_CHUNK.min(want - done);
        let radv = libc::radvisory {
            ra_offset: (start + done as u64) as libc::off_t,
            ra_count: count as libc::c_int,
        };
        // SAFETY: `fd` is an open read-only file descriptor for the duration of this loop and
        // `&radv` points to an initialized `libc::radvisory` passed to `F_RDADVISE`.
        if unsafe { libc::fcntl(fd, libc::F_RDADVISE, std::ptr::from_ref(&radv)) } < 0 {
            break;
        }
        done += count;
        *remaining = remaining.saturating_sub(count);
    }
    done > 0
}