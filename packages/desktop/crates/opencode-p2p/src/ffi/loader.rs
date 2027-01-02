//! Dynamic shared-library loader for `libblood_p2p` and safe `polling::Poller` handle guard.

#[cfg(unix)]
use std::ffi::CStr;
use std::ffi::{CString, c_void};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use crate::error::P2pError;

pub(super) struct DynHandle(*mut c_void);

// SAFETY: OS shared library handles from `dlopen` / `LoadLibraryW` are process-global and
// thread-safe to look up symbols from and keep open for the process lifetime.
#[allow(unsafe_code)]
unsafe impl Send for DynHandle {}
// SAFETY: Shared library handle is immutable once opened.
#[allow(unsafe_code)]
unsafe impl Sync for DynHandle {}

impl DynHandle {
    #[cfg(unix)]
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        use std::os::unix::ffi::OsStrExt;
        let cpath = CString::new(path.as_os_str().as_bytes())
            .map_err(|_| "path contains interior NUL byte".to_owned())?;
        // SAFETY: `cpath` is a valid NUL-terminated path; RTLD_NOW | RTLD_LOCAL resolves all
        // symbols eagerly without polluting the global symbol namespace.
        #[allow(unsafe_code)]
        let handle = unsafe { libc::dlopen(cpath.as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
        if handle.is_null() {
            // SAFETY: `dlerror` returns a thread-local C string describing the last dlopen error.
            #[allow(unsafe_code)]
            let err = unsafe {
                let ptr = libc::dlerror();
                if ptr.is_null() {
                    "dlopen failed".to_owned()
                } else {
                    CStr::from_ptr(ptr).to_string_lossy().into_owned()
                }
            };
            return Err(err);
        }
        Ok(Self(handle))
    }

    #[cfg(windows)]
    pub(super) fn open(path: &Path) -> Result<Self, String> {
        use std::os::windows::ffi::OsStrExt;
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        // SAFETY: `wide` is a valid NUL-terminated UTF-16 path.
        #[allow(unsafe_code)]
        let handle = unsafe {
            windows_sys::Win32::System::LibraryLoader::LoadLibraryW(wide.as_ptr())
        };
        if handle.is_null() {
            return Err(std::io::Error::last_os_error().to_string());
        }
        Ok(Self(handle))
    }

    #[cfg(unix)]
    pub(super) fn symbol(&self, name: &'static str) -> Result<*mut c_void, P2pError> {
        let cname = CString::new(name).map_err(|_| P2pError::MissingSymbol(name))?;
        // SAFETY: `self.0` is a valid `dlopen` handle and `cname` is a NUL-terminated symbol name.
        #[allow(unsafe_code)]
        let sym = unsafe { libc::dlsym(self.0, cname.as_ptr()) };
        if sym.is_null() {
            return Err(P2pError::MissingSymbol(name));
        }
        Ok(sym)
    }

    #[cfg(windows)]
    pub(super) fn symbol(&self, name: &'static str) -> Result<*mut c_void, P2pError> {
        let cname = CString::new(name).map_err(|_| P2pError::MissingSymbol(name))?;
        // SAFETY: `self.0` is a valid HMODULE and `cname` is a NUL-terminated ASCII symbol name.
        #[allow(unsafe_code)]
        let sym = unsafe {
            windows_sys::Win32::System::LibraryLoader::GetProcAddress(
                self.0,
                cname.as_ptr().cast::<u8>(),
            )
        };
        match sym {
            Some(fp) => Ok(fp as *mut c_void),
            None => Err(P2pError::MissingSymbol(name)),
        }
    }
}

fn lib_filenames() -> &'static [&'static str] {
    #[cfg(target_os = "windows")]
    {
        &["blood_p2p.dll", "libblood_p2p.dll"]
    }
    #[cfg(target_os = "macos")]
    {
        &["libblood_p2p.dylib"]
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        &["libblood_p2p.so"]
    }
}

#[cfg(debug_assertions)]
fn npm_platform_pkg() -> &'static str {
    #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
    {
        "p2p-linux-x64"
    }
    #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
    {
        "p2p-linux-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        "p2p-darwin-arm64"
    }
    #[cfg(all(target_os = "macos", target_arch = "x86_64"))]
    {
        "p2p-darwin-x64"
    }
    #[cfg(all(target_os = "windows", target_arch = "x86_64"))]
    {
        "p2p-win32-x64"
    }
    #[cfg(not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "aarch64"),
        all(target_os = "macos", target_arch = "x86_64"),
        all(target_os = "windows", target_arch = "x86_64"),
    )))]
    {
        "p2p-unknown"
    }
}

fn push_dir_candidates(out: &mut Vec<PathBuf>, dir: &Path) {
    for name in lib_filenames() {
        out.push(dir.join(name));
    }
}

/// Discovery order:
/// 1. `OPENCODE_P2P_LIB` (and `BLOOD_P2P_LIB` dev override)
/// 2. Executable directory (`libblood_p2p.{so,dylib}` / `blood_p2p.dll`)
/// 3. Platform application data directory (`opencode/p2p` and `opencode`)
/// 4. Debug-only dev fallback: `node_modules/@anomaly/p2p-<platform>-<arch>` and `blood-p2p/.build`
pub(super) fn candidate_paths() -> Vec<PathBuf> {
    let mut out = Vec::with_capacity(16);

    for key in ["OPENCODE_P2P_LIB", "BLOOD_P2P_LIB"] {
        if let Some(val) = std::env::var_os(key)
            && !val.is_empty()
        {
            out.push(PathBuf::from(val));
        }
    }

    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        push_dir_candidates(&mut out, exe_dir);
        #[cfg(target_os = "macos")]
        if let Some(contents_dir) = exe_dir.parent() {
            push_dir_candidates(&mut out, &contents_dir.join("Frameworks"));
        }
        #[cfg(all(unix, not(target_os = "macos")))]
        if let (Some(prefix_dir), Some(exe_name)) = (exe_dir.parent(), exe.file_name()) {
            push_dir_candidates(&mut out, &prefix_dir.join("lib").join(exe_name));
        }
    }

    #[cfg(target_os = "macos")]
    if let Some(home) = std::env::var_os("HOME") {
        let base = PathBuf::from(home).join("Library/Application Support/opencode");
        push_dir_candidates(&mut out, &base.join("p2p"));
        push_dir_candidates(&mut out, &base);
    }
    #[cfg(all(unix, not(target_os = "macos")))]
    {
        let data_root = std::env::var_os("XDG_DATA_HOME")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share")));
        if let Some(root) = data_root {
            let base = root.join("opencode");
            push_dir_candidates(&mut out, &base.join("p2p"));
            push_dir_candidates(&mut out, &base);
        }
    }
    #[cfg(windows)]
    {
        for key in ["LOCALAPPDATA", "APPDATA"] {
            if let Some(root) = std::env::var_os(key)
                && !root.is_empty()
            {
                let base = PathBuf::from(root).join("opencode");
                push_dir_candidates(&mut out, &base.join("p2p"));
                push_dir_candidates(&mut out, &base);
            }
        }
    }

    // Never dlopen native code from untrusted CWD/ancestor `node_modules` in release builds.
    #[cfg(debug_assertions)]
    {
        let pkg = npm_platform_pkg();
        let mut anchors = Vec::new();
        if let Ok(cwd) = std::env::current_dir() {
            anchors.push(cwd);
        }
        if let Ok(exe) = std::env::current_exe()
            && let Some(dir) = exe.parent()
        {
            anchors.push(dir.to_path_buf());
        }
        for anchor in anchors {
            for ancestor in anchor.ancestors().take(7) {
                push_dir_candidates(&mut out, &ancestor.join("node_modules/@anomaly").join(pkg));
                push_dir_candidates(
                    &mut out,
                    &ancestor.join("packages/core/node_modules/@anomaly").join(pkg),
                );
                push_dir_candidates(&mut out, &ancestor.join("blood-p2p/.build"));
            }
        }
    }

    out
}

/// Safe RAII guard owning a socket registered in a [`polling::Poller`].
///
/// Always deregisters the OS handle via [`Self::remove`] before the inner socket is dropped.
pub(crate) struct Polled<T> {
    poller: Option<Arc<polling::Poller>>,
    inner: T,
}

impl<T> Polled<T> {
    pub(crate) fn add<S>(
        poller: Arc<polling::Poller>,
        inner: T,
        source_of: impl FnOnce(&T) -> &S,
        interest: polling::Event,
    ) -> std::io::Result<Self>
    where
        S: polling::AsSource,
        for<'a> &'a S: polling::AsRawSource,
    {
        let src = source_of(&inner);
        // SAFETY: `Polled<T>` owns `inner` and callers explicitly call `remove(source_of)` before
        // dropping `Polled<T>` so the OS handle is always removed from `poller` before closing.
        #[allow(unsafe_code)]
        let res = unsafe { poller.add(src, interest) };
        match res {
            Ok(()) => Ok(Self { poller: Some(poller), inner }),
            Err(err) => {
                if err.kind() != std::io::ErrorKind::AlreadyExists {
                    poller.delete(src).ok();
                }
                Err(err)
            }
        }
    }

    pub(crate) fn get(&self) -> &T {
        &self.inner
    }

    pub(crate) fn get_mut(&mut self) -> &mut T {
        &mut self.inner
    }

    pub(crate) fn modify<S>(
        &self,
        source_of: impl FnOnce(&T) -> &S,
        interest: polling::Event,
    ) -> std::io::Result<()>
    where
        S: polling::AsSource,
    {
        match &self.poller {
            Some(poller) => poller.modify(source_of(&self.inner), interest),
            None => Err(std::io::Error::new(std::io::ErrorKind::NotConnected, "not registered")),
        }
    }

    pub(crate) fn remove<S>(mut self, source_of: impl FnOnce(&T) -> &S) -> T
    where
        S: polling::AsSource,
    {
        if let Some(poller) = self.poller.take() {
            poller.delete(source_of(&self.inner)).ok();
        }
        self.inner
    }
}