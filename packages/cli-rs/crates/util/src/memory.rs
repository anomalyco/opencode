//! Keeps the allocator from holding on to memory the program freed.
//!
//! glibc keeps freed memory for reuse. Its threshold for giving a buffer its own mapping rises to the size of the
//! largest one freed (up to 32 MiB), after which those buffers come from the heap and stay there when freed: a client
//! that decodes video frames, images and pages leaves hundreds of MB free in it. [`tune`] fixes the threshold;
//! [`release`] returns the free pages that remain. macOS keeps free pages in its zones until asked; Windows' heap and
//! musl's allocator return them on their own.

/// Bytes from which a buffer gets its own mapping, unmapped when freed. Fixing it keeps glibc from raising it. With
/// video playing, 256 KiB kept less at the peak but took twice the page faults.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
const MMAP_THRESHOLD: i32 = 512 << 10;

/// Fixes glibc's mapping and trim thresholds at [`MMAP_THRESHOLD`]. Call it before starting threads. Elsewhere it
/// does nothing.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn tune() {
    // SAFETY: `mallopt` takes no pointers and only sets the allocator's parameters.
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, MMAP_THRESHOLD);
        libc::mallopt(libc::M_TRIM_THRESHOLD, MMAP_THRESHOLD);
    }
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn tune() {}

/// Bytes the allocator holds free (glibc's `mallinfo2().fordblks`), or `None` where it cannot tell: off glibc, and
/// before glibc 2.33, which the release builds link against.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn free() -> Option<usize> {
    // SAFETY: the name is a C string, and `RTLD_DEFAULT` searches the libraries already loaded.
    let symbol = unsafe { libc::dlsym(libc::RTLD_DEFAULT, c"mallinfo2".as_ptr()) };
    if symbol.is_null() {
        return None;
    }
    // SAFETY: glibc's `mallinfo2` has this type; it takes no arguments and only reads the allocator's counters.
    let mallinfo2: unsafe extern "C" fn() -> libc::mallinfo2 = unsafe { std::mem::transmute(symbol) };
    // SAFETY: as above.
    Some(unsafe { mallinfo2() }.fordblks)
}

#[cfg(not(all(target_os = "linux", target_env = "gnu")))]
pub fn free() -> Option<usize> {
    None
}

/// Returns the allocator's free pages to the system: glibc's `malloc_trim(0)`, which gives back every whole free page
/// in every arena, or macOS's `malloc_zone_pressure_relief` over every zone. Returns whether anything went back.
/// It takes up to 20 ms with hundreds of MB free, so call it on idle.
#[cfg(all(target_os = "linux", target_env = "gnu"))]
#[allow(unsafe_code)]
pub fn release() -> bool {
    // SAFETY: `malloc_trim` takes no pointers; glibc serializes it with every other allocator call.
    unsafe { libc::malloc_trim(0) == 1 }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
pub fn release() -> bool {
    unsafe extern "C" {
        fn malloc_zone_pressure_relief(zone: *mut std::ffi::c_void, goal: usize) -> usize;
    }
    // SAFETY: a null zone asks every zone, and a goal of 0 asks for all they can; it takes no other pointers.
    unsafe { malloc_zone_pressure_relief(std::ptr::null_mut(), 0) > 0 }
}

#[cfg(not(any(all(target_os = "linux", target_env = "gnu"), target_os = "macos")))]
pub fn release() -> bool {
    false
}
