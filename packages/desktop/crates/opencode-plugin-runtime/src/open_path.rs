//! Opens a verified, non-executable local file or folder with the OS default application
//! (`System:OpenPath`), enforcing `browser_policy::verify_local_path`, executable/script/shortcut
//! blocking, CLSID blocking, headless no-op, off-UI-thread launch, and
//! `harness_log::record("openPath", ...)` so proof runs never launch desktop apps.

#![forbid(unsafe_code)]

#[cfg(not(target_arch = "wasm32"))]
use std::path::Path;

#[cfg(not(target_arch = "wasm32"))]
struct PackedExtensions {
    off: [u16; BLOCKED_COUNT + 1],
    pool: [u8; BLOCKED_POOL_LEN],
}

#[cfg(not(target_arch = "wasm32"))]
const fn blocked_dims() -> (usize, usize) {
    let (mut total, mut max_len, mut i) = (0usize, 0usize, 0usize);
    while i < BLOCKED_COUNT {
        let len = RAW_BLOCKED_EXTENSIONS[i].len();
        total += len;
        if len > max_len {
            max_len = len;
        }
        i += 1;
    }
    (total, max_len)
}

#[cfg(not(target_arch = "wasm32"))]
const fn bytes_lt(a: &[u8], b: &[u8]) -> bool {
    let len = if a.len() < b.len() { a.len() } else { b.len() };
    let mut i = 0usize;
    while i < len {
        if a[i] != b[i] {
            return a[i] < b[i];
        }
        i += 1;
    }
    a.len() < b.len()
}

#[cfg(not(target_arch = "wasm32"))]
const fn pack_blocked_extensions() -> PackedExtensions {
    let mut sorted = [""; BLOCKED_COUNT];
    let mut i = 0usize;
    while i < BLOCKED_COUNT {
        let ext = RAW_BLOCKED_EXTENSIONS[i];
        let bytes = ext.as_bytes();
        assert!(!bytes.is_empty(), "blocked extension must be non-empty");
        let mut k = 0usize;
        while k < bytes.len() {
            assert!(
                bytes[k].is_ascii() && !bytes[k].is_ascii_uppercase(),
                "blocked extension must be lowercase ASCII",
            );
            k += 1;
        }
        let mut m = i;
        while m > 0 && bytes_lt(bytes, sorted[m - 1].as_bytes()) {
            sorted[m] = sorted[m - 1];
            m -= 1;
        }
        assert!(m == 0 || bytes_lt(sorted[m - 1].as_bytes(), bytes), "duplicate blocked extension");
        sorted[m] = ext;
        i += 1;
    }
    let mut out = PackedExtensions { off: [0; BLOCKED_COUNT + 1], pool: [0; BLOCKED_POOL_LEN] };
    let (mut pos, mut p) = (0usize, 0usize);
    while p < BLOCKED_COUNT {
        assert!(pos <= u16::MAX as usize, "blocked extension offset overflows u16");
        out.off[p] = pos as u16;
        let bytes = sorted[p].as_bytes();
        let mut j = 0usize;
        while j < bytes.len() {
            out.pool[pos] = bytes[j];
            pos += 1;
            j += 1;
        }
        p += 1;
    }
    assert!(pos <= u16::MAX as usize && pos == BLOCKED_POOL_LEN, "blocked extension pool length mismatch");
    out.off[BLOCKED_COUNT] = pos as u16;
    out
}

#[cfg(not(target_arch = "wasm32"))]
const BLOCKED_COUNT: usize = RAW_BLOCKED_EXTENSIONS.len();
#[cfg(not(target_arch = "wasm32"))]
const BLOCKED_DIMS: (usize, usize) = blocked_dims();
#[cfg(not(target_arch = "wasm32"))]
const BLOCKED_POOL_LEN: usize = BLOCKED_DIMS.0;
#[cfg(not(target_arch = "wasm32"))]
const MAX_BLOCKED_EXT_LEN: usize = BLOCKED_DIMS.1;
/// Relocation-free `.rodata` pool packed and sorted at compile time from [`RAW_BLOCKED_EXTENSIONS`].
#[cfg(not(target_arch = "wasm32"))]
static BLOCKED_EXTENSIONS: PackedExtensions = pack_blocked_extensions();

/// Dangerous shell-executable, installer, script, and shortcut extensions refused by `System:OpenPath`.
#[cfg(not(target_arch = "wasm32"))]
const RAW_BLOCKED_EXTENSIONS: &[&str] = &[
    "exe", "bat", "cmd", "com", "ps1", "vbs", "vbe", "js", "jse", "wsf", "wsh", "hta", "lnk",
    "url", "msi", "msp", "scr", "scf", "pif", "reg", "command", "tool", "terminal", "webloc",
    "desktop", "cpl", "msc", "chm", "inf", "appref-ms", "settingcontent-ms", "library-ms",
    "search-ms", "jar", "msix", "appx", "msixbundle", "appxbundle", "inetloc", "fileloc", "scpt",
    "applescript", "mobileconfig",
];

#[cfg(not(target_arch = "wasm32"))]
fn is_blocked_extension(ext: &str) -> bool {
    let bytes = ext.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_BLOCKED_EXT_LEN || !bytes.is_ascii() {
        return false;
    }
    let mut buf = [0u8; MAX_BLOCKED_EXT_LEN];
    for (dst, &b) in buf.iter_mut().zip(bytes) {
        *dst = b.to_ascii_lowercase();
    }
    let key = &buf[..bytes.len()];
    let (mut lo, mut hi) = (0usize, BLOCKED_COUNT);
    while lo < hi {
        let mid = usize::midpoint(lo, hi);
        let entry = &BLOCKED_EXTENSIONS.pool
            [BLOCKED_EXTENSIONS.off[mid] as usize..BLOCKED_EXTENSIONS.off[mid + 1] as usize];
        match entry.cmp(key) {
            core::cmp::Ordering::Less => lo = mid + 1,
            core::cmp::Ordering::Greater => hi = mid,
            core::cmp::Ordering::Equal => return true,
        }
    }
    false
}

/// Strips Windows' `\\?\` verbatim prefix ONLY for local drive paths (`\\?\C:\...`),
/// never for `\\?\UNC\...` or device namespace paths.
#[cfg(not(target_arch = "wasm32"))]
fn strip_local_drive_verbatim(raw: &str) -> &str {
    if let Some(rest) = raw.strip_prefix("\\\\?\\") {
        let b = rest.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'\\' || b[2] == b'/') {
            return rest;
        }
    }
    raw
}

#[cfg(not(target_arch = "wasm32"))]
fn is_blocked_target(path: &Path, verified_str: &str, is_dir: bool) -> bool {
    if browser_policy::is_clsid_folder_name(verified_str) || browser_policy::is_macos_bundle(verified_str) {
        return true;
    }
    if !is_dir {
        if let Some(ext) = Path::new(verified_str).extension().and_then(|e| e.to_str())
            && is_blocked_extension(ext)
        {
            return true;
        }
        if let Some(ext) = path.extension().and_then(|e| e.to_str())
            && is_blocked_extension(ext)
        {
            return true;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            if let Ok(meta) = std::fs::metadata(verified_str)
                && meta.is_file()
                && (meta.permissions().mode() & 0o111 != 0)
            {
                return true;
            }
        }
    }
    false
}

/// Validates and opens `abs_path` (already confined to an allowed root by the caller) with the OS
/// default application. Validation and harness recording happen synchronously; actual OS launch
/// runs off the UI thread so the 120 Hz loop never stalls.
#[cfg(not(target_arch = "wasm32"))]
pub fn open_local_path(abs_path: &Path) -> bool {
    let Some(raw) = abs_path.to_str() else {
        return false;
    };
    let clean_raw = strip_local_drive_verbatim(raw);
    let Ok(verified) = browser_policy::verify_local_path(clean_raw) else {
        return false;
    };
    if is_blocked_target(abs_path, &verified.path, verified.is_dir) {
        return false;
    }
    if harness_log::record("openPath", &[("path", &verified.path)]) {
        return true;
    }
    if rune::is_headless() {
        return true;
    }
    rune::open_path(&verified.path).is_ok()
}

#[cfg(target_arch = "wasm32")]
pub fn open_local_path(_abs_path: &std::path::Path) -> bool {
    false
}
