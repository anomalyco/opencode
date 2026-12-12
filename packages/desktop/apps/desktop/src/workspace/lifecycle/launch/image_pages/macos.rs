//! macOS adapter for `launch::image_pages`: main-thread Mach-O discovery via the static link-time
//! `_mh_execute_header` symbol (plus any statically linked `libopencode_layer_*.dylib` loaded at
//! launch), `32 MiB` `__TEXT` head cold prefetch, `128 KiB`-chunked `madvise(MADV_WILLNEED)`,
//! `QOS_CLASS_UTILITY` worker QoS, and `mincore` working-set capture.
//!
//! `image()` runs synchronously on the main thread inside `ask()` before the `"image-pages"`
//! worker thread is spawned, passing owned immutable image descriptors to the worker so dyld
//! image tables are never walked concurrently with startup.
//!
//! Windows' second step (`touch()`) is skipped on macOS: `madvise(MADV_WILLNEED)` warms UBC
//! without forcing eager process RSS or competing with the main thread's page faults.
// Inspecting this process's own loaded Mach-O headers, advising its mapping, setting thread QoS,
// and querying `mincore` are libc/dyld FFI; each unsafe block documents its invariants.
#![allow(unsafe_code)]

use std::ffi::{CStr, c_char, c_void};

use super::{AWAY_SAMPLES, Image, ImageBase, Runs, SAMPLES, join, push_page};

/// Hard cap on unprofiled first-launch cold prefetch (32 MiB of `__TEXT` head, matching
/// `apps/desktop/pgo/startup-order.txt`).
const MAX_COLD_BYTES: usize = 32 * 1024 * 1024;
/// Byte gap below which adjacent runs are merged into one `madvise(MADV_WILLNEED)` range
/// (64 KiB = 4 pages on 16 KiB Apple Silicon, 16 pages on 4 KiB x86_64; page cache only).
const ASK_JOIN_BYTES: usize = 64 * 1024;
/// One `madvise(MADV_WILLNEED)` call's byte size (128 KiB: aligned to both 16 KiB and 4 KiB).
const ASK: usize = 128 * 1024;
/// 64-bit Mach-O header magic (`MH_MAGIC_64` from `<mach-o/loader.h>`).
const MH_MAGIC_64: u32 = 0xfeed_facf;
/// Mach-O load command ID for the 16-byte build UUID (`LC_UUID`).
const LC_UUID: u32 = 0x1b;
/// Pages queried per `mincore` call (4096 pages = 64 MiB on 16 KiB Apple Silicon, 4 KiB vec).
const MINCORE_CHUNK_PAGES: usize = 4096;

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

unsafe extern "C" {
    /// Linker-synthesized header of the main Mach-O executable, mapped and immutable for the
    /// lifetime of the process.
    static _mh_execute_header: MachHeader64;
    fn _dyld_image_count() -> u32;
    fn _dyld_get_image_header(image_index: u32) -> *const MachHeader64;
    fn _dyld_get_image_vmaddr_slide(image_index: u32) -> isize;
    fn _dyld_get_image_name(image_index: u32) -> *const c_char;
}

#[repr(C)]
#[derive(Clone, Copy)]
struct LoadCommand {
    cmd: u32,
    cmdsize: u32,
}

#[repr(C)]
#[derive(Clone, Copy)]
struct UuidCommand {
    cmd: u32,
    cmdsize: u32,
    uuid: [u8; 16],
}

/// Owned immutable descriptor of a statically linked `libopencode_layer_*.dylib` discovered on the
/// main thread before spawning the worker. Because layer dylibs are `LC_LOAD_DYLIB`-linked into
/// the main executable (never `dlclose`d), `base` and `sections` stay mapped for process lifetime.
pub(super) struct ExtraImage {
    base: ImageBase,
    sections: Runs,
}

pub(super) struct Config;

impl Config {
    pub(super) fn from_env() -> Self {
        Self
    }

    pub(super) fn can_touch(&self) -> bool {
        false
    }
}

pub(super) fn probe_params(_has_list: bool) -> (u32, u32) {
    (SAMPLES, AWAY_SAMPLES)
}

pub(super) fn lower_priority() {
    // The rest waits for `FIRST_FRAME` and must not compete with the launch on P-cores.
    // SAFETY: lowers only the calling worker thread's QoS class; errors leave QoS unchanged.
    unsafe {
        libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_UTILITY, 0);
    }
}

pub(super) fn touch(_image: &Image, _runs: &[(u32, u32)], _config: &Config) {}

/// First-launch cold prefetch range: the head of `__TEXT` capped at [`MAX_COLD_BYTES`], where
/// `apps/desktop/pgo/startup-order.txt` packs startup functions contiguously.
pub(super) fn cold_runs(image: &Image) -> Runs {
    let source = if image.text.is_empty() { &image.sections } else { &image.text };
    let mut out = Runs::new();
    let mut rem = (MAX_COLD_BYTES / image.page).max(1) as u32;
    for &(first, len) in source {
        if rem == 0 {
            break;
        }
        let take = len.min(rem);
        if take > 0 {
            out.push((first, take));
            rem -= take;
        }
    }
    out
}

struct ParsedImage {
    base: ImageBase,
    stamp: u32,
    max_end_bytes: usize,
    text: Runs,
    sections: Runs,
}

fn seg_name(raw: &[c_char; 16]) -> &[u8] {
    // SAFETY: `c_char` and `u8` have size 1, alignment 1, and all bit patterns are valid.
    let bytes = unsafe { std::slice::from_raw_parts(raw.as_ptr().cast::<u8>(), raw.len()) };
    let len = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    &bytes[..len]
}

fn is_layer_dylib(name: *const c_char) -> bool {
    if name.is_null() {
        return false;
    }
    // SAFETY: called synchronously on the main thread before worker spawn; `_dyld_get_image_name`
    // returns a valid NUL-terminated path for loaded startup images.
    let Ok(path) = unsafe { CStr::from_ptr(name) }.to_str() else { return false };
    let file = path.rsplit('/').next().unwrap_or(path);
    file.starts_with("libopencode_layer_") && file.ends_with(".dylib")
}

fn parse_macho(header: *const MachHeader64, slide: Option<isize>, page: usize) -> Option<ParsedImage> {
    if header.is_null() {
        return None;
    }
    // SAFETY: `header` points to a mapped process-lifetime `mach_header_64` (`_mh_execute_header`
    // or a statically linked layer dylib captured on the main thread at startup).
    let hdr = unsafe { header.read_unaligned() };
    if hdr.magic != MH_MAGIC_64 {
        return None;
    }
    let base_ptr = header.cast::<u8>();
    let base_addr = base_ptr.addr();
    // SAFETY: Mach-O load commands immediately follow `mach_header_64` within `__TEXT`.
    let cmds_base = unsafe { header.add(1).cast::<u8>() };
    let sizeofcmds = hdr.sizeofcmds as usize;
    let mut cmd_off = 0usize;
    let mut raw_segs: Vec<(bool, u64, u64)> = Vec::new();
    let mut text_vmaddr: Option<u64> = None;
    let mut uuid: Option<[u8; 16]> = None;

    for _ in 0..hdr.ncmds {
        if cmd_off.checked_add(size_of::<LoadCommand>()).is_none_or(|end| end > sizeofcmds) {
            break;
        }
        // SAFETY: bounds checked against `hdr.sizeofcmds` inside the mapped Mach-O header.
        let lc = unsafe { cmds_base.add(cmd_off).cast::<LoadCommand>().read_unaligned() };
        let cmdsize = lc.cmdsize as usize;
        if cmdsize < size_of::<LoadCommand>() || cmd_off.checked_add(cmdsize).is_none_or(|end| end > sizeofcmds) {
            break;
        }
        if lc.cmd == libc::LC_SEGMENT_64 && cmdsize >= size_of::<libc::segment_command_64>() {
            // SAFETY: `cmdsize >= size_of::<segment_command_64>()` and fits within `sizeofcmds`.
            let seg = unsafe { cmds_base.add(cmd_off).cast::<libc::segment_command_64>().read_unaligned() };
            let name = seg_name(&seg.segname);
            let is_text = name == b"__TEXT";
            if (is_text || name == b"__DATA_CONST") && seg.vmsize > 0 && (seg.initprot & libc::VM_PROT_READ) != 0 {
                if is_text && text_vmaddr.is_none() {
                    text_vmaddr = Some(seg.vmaddr);
                }
                raw_segs.push((is_text, seg.vmaddr, seg.vmsize));
            }
        } else if lc.cmd == LC_UUID && cmdsize >= size_of::<UuidCommand>() {
            // SAFETY: `cmdsize >= size_of::<UuidCommand>()` and fits within `sizeofcmds`.
            let cmd = unsafe { cmds_base.add(cmd_off).cast::<UuidCommand>().read_unaligned() };
            uuid = Some(cmd.uuid);
        }
        cmd_off += cmdsize;
    }

    let mut text = Runs::new();
    let mut sections = Runs::new();
    let mut max_end_bytes = 0usize;
    for (is_text, vmaddr, vmsize) in raw_segs {
        let off = match slide {
            Some(s) => (vmaddr as usize).wrapping_add_signed(s).checked_sub(base_addr),
            None => text_vmaddr.and_then(|t0| vmaddr.checked_sub(t0)).and_then(|d| usize::try_from(d).ok()),
        };
        let Some(off) = off else { continue };
        let Some(end_off) = off.checked_add(vmsize as usize) else { continue };
        let start_page = off.div_ceil(page);
        let end_page = end_off / page;
        if end_page > start_page
            && let (Ok(first), Ok(len)) = (u32::try_from(start_page), u32::try_from(end_page - start_page))
        {
            if is_text {
                text.push((first, len));
            }
            sections.push((first, len));
            max_end_bytes = max_end_bytes.max(end_page.saturating_mul(page));
        }
    }

    let stamp = match uuid {
        Some(bytes) => {
            let word = |i: usize| u32::from_le_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
            word(0) ^ word(4).rotate_left(7) ^ word(8).rotate_left(13) ^ word(12).rotate_left(19)
        }
        None => hdr.ncmds ^ hdr.sizeofcmds.rotate_left(16),
    };
    Some(ParsedImage {
        base: ImageBase::from_ptr(base_ptr),
        stamp,
        max_end_bytes,
        text: join(text, 0),
        sections: join(sections, 0),
    })
}

/// Discovers this process's main Mach-O image via `_mh_execute_header` and any already-loaded
/// `libopencode_layer_*.dylib` synchronously on the main thread before spawning the worker.
pub(super) fn image() -> Option<Image> {
    // SAFETY: `sysconf(_SC_PAGESIZE)` takes no pointers and returns the kernel page size.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|p| p.is_power_of_two())?;
    let main = parse_macho(&raw const _mh_execute_header, None, page)?;
    if main.sections.is_empty() || main.max_end_bytes == 0 {
        return None;
    }

    let mut extra_layers = Vec::new();
    let mut extra_stamp = 0u32;
    // SAFETY: called synchronously at the top of `main` before worker threads spawn, so the dyld
    // image table is not mutated concurrently during this `< 50 us` scan.
    let count = unsafe { _dyld_image_count() };
    for i in 0..count {
        // SAFETY: `i < count` is a valid index into the startup dyld image table.
        let name = unsafe { _dyld_get_image_name(i) };
        if !is_layer_dylib(name) {
            continue;
        }
        // SAFETY: `i < count` is a valid index into the startup dyld image table.
        let header = unsafe { _dyld_get_image_header(i) };
        // SAFETY: `i < count` is a valid index into the startup dyld image table.
        let slide = unsafe { _dyld_get_image_vmaddr_slide(i) };
        if let Some(parsed) = parse_macho(header, Some(slide), page)
            && !parsed.sections.is_empty()
        {
            extra_stamp ^= parsed.stamp.rotate_left(5);
            extra_layers.push(ExtraImage { base: parsed.base, sections: parsed.sections });
        }
    }

    let pages = u32::try_from(main.max_end_bytes.div_ceil(page)).ok()?;
    Some(Image {
        base: main.base,
        page,
        stamp: main.stamp ^ extra_stamp,
        size: u32::try_from(main.max_end_bytes).unwrap_or(u32::MAX),
        pages,
        text: main.text,
        sections: main.sections,
        extra_layers,
    })
}

/// `runs` clipped to `sections`, with near neighbours joined at `gap`.
fn within(sections: &[(u32, u32)], runs: &[(u32, u32)], gap: u32) -> Runs {
    join(runs.to_vec(), gap)
        .into_iter()
        .flat_map(|(first, pages)| {
            sections.iter().filter_map(move |&(section, len)| {
                let (from, to) = (first.max(section), (first + pages).min(section + len));
                (from < to).then(|| (from, to - from))
            })
        })
        .collect()
}

fn advise_runs(base: ImageBase, page: usize, runs: &[(u32, u32)], max_bytes: Option<usize>) {
    let mut remaining = max_bytes.unwrap_or(usize::MAX);
    for &(first, pages) in runs {
        if remaining == 0 {
            break;
        }
        let (mut off, end) = (first as usize * page, (first + pages) as usize * page);
        while off < end && remaining > 0 {
            let len = ASK.min(end - off).min(remaining);
            // SAFETY: page-aligned range inside a readable mapped segment of this process's
            // process-lifetime image (`_mh_execute_header` or statically linked layer dylib);
            // `MADV_WILLNEED` does not modify memory and failures are harmless.
            unsafe { libc::madvise(base.at(off).cast_mut().cast(), len, libc::MADV_WILLNEED) };
            off += len;
            remaining = remaining.saturating_sub(len);
        }
    }
}

/// Asks the kernel to read `runs` (and any loaded `libopencode_layer_*.dylib` segments) into UBC.
pub(super) fn prefetch(image: &Image, runs: &[(u32, u32)], _config: &Config) {
    let gap = (ASK_JOIN_BYTES / image.page).max(1) as u32;
    let clipped = within(&image.sections, runs, gap);
    advise_runs(image.base, image.page, &clipped, None);
    for layer in &image.extra_layers {
        advise_runs(layer.base, image.page, &layer.sections, Some(MAX_COLD_BYTES));
    }
}

/// Captures resident pages of `__TEXT` and `__DATA_CONST` via `mincore` (preferring
/// `MINCORE_REFERENCED` pages faulted by this process over speculative UBC-only pages, falling
/// back to `MINCORE_INCORE` if reference bits are unavailable). Returns `None` on syscall error
/// so an existing `launch-pages.bin` is never clobbered.
pub(super) fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let mut referenced = Runs::new();
    let mut incore = Runs::new();
    let mut vec = vec![0u8; MINCORE_CHUNK_PAGES];

    for &(first, pages) in &image.sections {
        let mut done = 0u32;
        while done < pages {
            let chunk = (pages - done).min(MINCORE_CHUNK_PAGES as u32);
            let addr = image.base.at((first + done) as usize * image.page).cast::<c_void>();
            let len = chunk as usize * image.page;
            // SAFETY: `addr` is page-aligned within a mapped segment of `_mh_execute_header` for
            // `len` bytes, and `vec` has capacity `>= chunk` (`len / page`).
            let rc = unsafe { libc::mincore(addr, len, vec.as_mut_ptr().cast::<c_char>()) };
            if rc != 0 {
                return None;
            }
            for (i, &flags) in vec[..chunk as usize].iter().enumerate() {
                let page = first + done + i as u32;
                if flags & (libc::MINCORE_REFERENCED as u8) != 0 {
                    push_page(&mut referenced, page);
                }
                if flags & (libc::MINCORE_INCORE as u8) != 0 {
                    push_page(&mut incore, page);
                }
            }
            done += chunk;
        }
    }
    Some(if !referenced.is_empty() { referenced } else { incore })
}