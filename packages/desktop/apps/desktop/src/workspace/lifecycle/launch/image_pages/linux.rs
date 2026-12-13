//! Linux adapter for `launch::image_pages`: `dl_iterate_phdr` `PT_LOAD` discovery + `x86_64` /
//! `aarch64` `32 MiB` cold head, `128 KiB`-chunked `madvise(MADV_WILLNEED)`, per-thread
//! `setpriority`, and `/proc/self/pagemap` working-set capture.
//!
//! Windows' second step (`touch()`) is intentionally skipped on Linux: `MADV_POPULATE_READ`
//! regressed warm launch time, and a fault on a cached page maps its neighbours too.
// Reading this process's own program headers and advising the kernel about its own mapping is
// libc; each block says what it relies on.
#![allow(unsafe_code)]

use std::os::unix::fs::{FileExt, MetadataExt};

use super::{AWAY_SAMPLES, Image, Runs, SAMPLES, join, push_page};

/// Hard cap on unprofiled first-launch cold prefetch on `x86_64` and `aarch64` (32 MiB of
/// executable segment head, matching `apps/desktop/pgo/startup-order-linux.txt`).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
const MAX_COLD_BYTES: usize = 32 * 1024 * 1024;
/// Runs at most this far apart are asked for as one `madvise(MADV_WILLNEED)` range (page cache
/// only; does not store gap pages in `launch-pages.bin`).
const ASK_JOIN: u32 = 16;
/// One `madvise(MADV_WILLNEED)` call's bytes: the kernel reads no more per call than the larger
/// of the device's largest read and its read-ahead window, and 128 KiB is the least either is.
const ASK: usize = 128 * 1024;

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
    // The rest waits for the first frame and must not compete with the launch: on Linux a thread
    // has a niceness of its own.
    // SAFETY: this thread's own id; a refusal leaves the thread as it was.
    unsafe { libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, 10) };
}

pub(super) fn touch(_image: &Image, _runs: &[(u32, u32)], _config: &Config) {}

/// First-launch cold prefetch range on `x86_64` and `aarch64`: the head of executable `.text`
/// capped at [`MAX_COLD_BYTES`], where `startup-order-linux.txt` packs startup functions
/// contiguously.
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
pub(super) fn cold_runs(image: &Image) -> Runs {
    let source = if image.exec.is_empty() { &image.sections } else { &image.exec };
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

/// Without link-order symbol packing (non-`x86_64`/`aarch64`), startup pages span the entire
/// image; ask for all readable non-writable segments into the page cache (zero process RSS cost).
#[cfg(not(any(target_arch = "x86_64", target_arch = "aarch64")))]
pub(super) fn cold_runs(image: &Image) -> Runs {
    image.sections.clone()
}

/// This process's exe, from its program headers in memory.
pub(super) fn image() -> Option<Image> {
    struct Load {
        at: usize,
        len: usize,
        flags: u32,
    }
    struct Found {
        base: super::ImageBase,
        loads: Vec<Load>,
    }
    /// The first object the loader reports is the program itself.
    unsafe extern "C" fn first(info: *mut libc::dl_phdr_info, _size: libc::size_t, data: *mut libc::c_void) -> libc::c_int {
        // SAFETY: the loader passes a valid object description for the length of the call, with
        // `dlpi_phnum` program headers at `dlpi_phdr`; `data` is the `Found` this call was given.
        unsafe {
            let (info, found) = (&*info, &mut *data.cast::<Found>());
            let base_ptr = if info.dlpi_phdr.is_null() {
                std::ptr::without_provenance(info.dlpi_addr as usize)
            } else {
                info.dlpi_phdr.cast::<u8>().with_addr(info.dlpi_addr as usize)
            };
            found.base = super::ImageBase::from_ptr(base_ptr);
            if !info.dlpi_phdr.is_null() {
                found.loads = std::slice::from_raw_parts(info.dlpi_phdr, info.dlpi_phnum as usize)
                    .iter()
                    .filter(|header| header.p_type == libc::PT_LOAD)
                    .map(|header| Load { at: header.p_vaddr as usize, len: header.p_memsz as usize, flags: header.p_flags })
                    .collect();
            }
        }
        1
    }
    let mut found = Found { base: super::ImageBase::from_ptr(std::ptr::null()), loads: Vec::new() };
    // SAFETY: the callback only reads what the loader hands it and writes to `found`, which
    // outlives the call.
    unsafe { libc::dl_iterate_phdr(Some(first), (&raw mut found).cast()) };
    // SAFETY: no pointers; the answer is a number.
    let page = usize::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok().filter(|page| page.is_power_of_two())?;
    let end = found.loads.iter().map(|load| load.at + load.len).max()?;
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    let mut exec = Runs::new();
    let mut sections = Runs::new();
    for load in &found.loads {
        if load.len == 0 || load.flags & libc::PF_R == 0 || load.flags & libc::PF_W != 0 {
            continue;
        }
        let run = ((load.at / page) as u32, (load.at % page + load.len).div_ceil(page) as u32);
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        if load.flags & libc::PF_X != 0 {
            exec.push(run);
        }
        sections.push(run);
    }
    let file = std::fs::metadata("/proc/self/exe").ok()?;
    Some(Image {
        base: found.base,
        page,
        stamp: (file.mtime() as u32) ^ (file.mtime_nsec() as u32).rotate_left(16),
        size: file.len() as u32,
        pages: u32::try_from(end.div_ceil(page)).ok()?,
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        exec,
        sections,
    })
}

/// `runs` cut down to the image's code and constants, with near neighbours joined at `gap`.
fn within(image: &Image, runs: &[(u32, u32)], gap: u32) -> Runs {
    join(runs.to_vec(), gap)
        .into_iter()
        .flat_map(|(first, pages)| {
            image.sections.iter().filter_map(move |&(section, len)| {
                let (from, to) = (first.max(section), (first + pages).min(section + len));
                (from < to).then(|| (from, to - from))
            })
        })
        .collect()
}

/// Asks the kernel to start reading `runs` into the page cache.
pub(super) fn prefetch(image: &Image, runs: &[(u32, u32)], _config: &Config) {
    for (first, pages) in within(image, runs, ASK_JOIN) {
        let (mut off, end) = (first as usize * image.page, (first + pages) as usize * image.page);
        while off < end {
            let len = ASK.min(end - off);
            // SAFETY: a page-aligned range inside this process's own code or constants
            // (`within`); the call changes no memory and its failure leaves the launch as it was.
            unsafe { libc::madvise(image.base.at(off).cast_mut().cast(), len, libc::MADV_WILLNEED) };
            off += len;
        }
    }
}

/// The pages of the image's code and constants this process has mapped now (exact contiguous runs),
/// or `None` if `/proc/self/pagemap` cannot be opened or read for any section (so an existing list
/// is never clobbered).
pub(super) fn held(image: &Image) -> Option<Runs> {
    if image.sections.is_empty() {
        return None;
    }
    let pagemap = std::fs::File::open("/proc/self/pagemap").ok()?;
    let mut runs = Runs::new();
    for &(first, pages) in &image.sections {
        // One 64-bit entry per page of the address space; bit 63 says the page is present.
        let mut entries = vec![0u8; pages as usize * 8];
        let at = ((image.base.addr() / image.page) as u64 + u64::from(first)) * 8;
        pagemap.read_exact_at(&mut entries, at).ok()?;
        for (i, entry) in entries.as_chunks::<8>().0.iter().enumerate() {
            if entry[7] & 0x80 == 0 {
                continue;
            }
            push_page(&mut runs, first + i as u32);
        }
    }
    Some(runs)
}
