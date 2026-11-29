use std::slice;

/// Shared C-ABI return buffer passed across FFI without per-call JS heap overhead.
#[repr(C)]
pub struct FfiBuf {
    pub ptr: *mut u8,
    pub len: usize,
    pub cap: usize,
    pub code: u32,
}

impl FfiBuf {
    /// Writes a `Vec<u8>` into `out` and transfers ownership to the FFI caller until `opencode_buf_free`.
    pub unsafe fn write_vec(out: *mut FfiBuf, mut data: Vec<u8>, code: u32) -> u32 {
        if out.is_null() {
            return code;
        }
        let ptr = data.as_mut_ptr();
        let len = data.len();
        let cap = data.capacity();
        std::mem::forget(data);
        // SAFETY: Caller guarantees `out` points to a valid, aligned `FfiBuf`.
        unsafe {
            *out = FfiBuf { ptr, len, cap, code };
        }
        code
    }

    /// Writes a UTF-8 string into `out`.
    pub unsafe fn write_string(out: *mut FfiBuf, s: String, code: u32) -> u32 {
        // SAFETY: Caller guarantees `out` is valid.
        unsafe { Self::write_vec(out, s.into_bytes(), code) }
    }

    /// Serializes `value` as JSON and writes it into `out`.
    pub unsafe fn write_json<T: serde::Serialize>(out: *mut FfiBuf, value: &T, code: u32) -> u32 {
        match serde_json::to_vec(value) {
            Ok(bytes) => unsafe { Self::write_vec(out, bytes, code) },
            Err(err) => unsafe { Self::write_string(out, err.to_string(), 1) },
        }
    }
}

/// Reads a UTF-8 slice from raw FFI `(ptr, len)` arguments.
pub unsafe fn read_str<'a>(ptr: *const u8, len: usize) -> Result<&'a str, String> {
    if len == 0 {
        return Ok("");
    }
    if ptr.is_null() {
        return Err("null string pointer".to_owned());
    }
    // SAFETY: Caller passes valid buffer `(ptr, len)` for the duration of the FFI call.
    let bytes = unsafe { slice::from_raw_parts(ptr, len) };
    std::str::from_utf8(bytes).map_err(|e| format!("invalid UTF-8: {e}"))
}

/// Copies `len` bytes from a previously returned `FfiBuf` pointer into `dest` and frees the Rust buffer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_buf_take(ptr_val: u64, len: usize, cap: usize, dest: *mut u8) {
    let ptr = ptr_val as *mut u8;
    if !ptr.is_null() && len > 0 && !dest.is_null() {
        // SAFETY: `ptr` is valid for `len` bytes and `dest` is caller-allocated for at least `len` bytes.
        unsafe {
            std::ptr::copy_nonoverlapping(ptr, dest, len);
        }
    }
    if !ptr.is_null() && cap > 0 {
        // SAFETY: `(ptr, len, cap)` came from `Vec::into_raw_parts` in `FfiBuf::write_vec`.
        unsafe {
            drop(Vec::from_raw_parts(ptr, len, cap));
        }
    }
}

/// Frees a buffer previously returned through `FfiBuf`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_buf_free(ptr_val: u64, len: usize, cap: usize) {
    let ptr = ptr_val as *mut u8;
    if !ptr.is_null() && cap > 0 {
        // SAFETY: `(ptr, len, cap)` came from `Vec::into_raw_parts` in `FfiBuf::write_vec`.
        unsafe {
            drop(Vec::from_raw_parts(ptr, len, cap));
        }
    }
}

pub(crate) fn memory_trim() -> bool {
    #[cfg(all(target_os = "linux", target_env = "gnu"))]
    {
        // SAFETY: `malloc_trim(0)` takes no pointers and is thread-safe under glibc.
        return unsafe { libc::malloc_trim(0) == 1 };
    }
    #[cfg(not(all(target_os = "linux", target_env = "gnu")))]
    {
        false
    }
}

/// Returns resident memory pages from the native allocator back to the OS when supported.
#[unsafe(no_mangle)]
pub extern "C" fn opencode_memory_trim() -> u8 {
    u8::from(memory_trim())
}

/// Reads current process RSS and VmHWM (peak RSS) in bytes from `/proc/self/status` on Linux/Android.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn opencode_process_memory_info(out: *mut FfiBuf) -> u32 {
    #[derive(serde::Serialize)]
    struct MemInfo {
        rss_bytes: u64,
        peak_rss_bytes: u64,
        data_bytes: u64,
    }
    let mut info = MemInfo {
        rss_bytes: 0,
        peak_rss_bytes: 0,
        data_bytes: 0,
    };
    if let Ok(status) = std::fs::read_to_string("/proc/self/status") {
        for line in status.lines() {
            if let Some(val) = line.strip_prefix("VmRSS:") {
                info.rss_bytes = parse_proc_kb(val) * 1024;
            } else if let Some(val) = line.strip_prefix("VmHWM:") {
                info.peak_rss_bytes = parse_proc_kb(val) * 1024;
            } else if let Some(val) = line.strip_prefix("VmData:") {
                info.data_bytes = parse_proc_kb(val) * 1024;
            }
        }
    }
    unsafe { FfiBuf::write_json(out, &info, 0) }
}

fn parse_proc_kb(raw: &str) -> u64 {
    raw.split_whitespace()
        .next()
        .and_then(|num| num.parse::<u64>().ok())
        .unwrap_or(0)
}
