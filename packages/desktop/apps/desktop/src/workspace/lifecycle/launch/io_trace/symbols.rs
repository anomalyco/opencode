//! Resolves captured return addresses to `file:line` through dbghelp, after the run.

use std::ffi::c_void;

/// dbghelp for this process, opened in [`super::take`] after the run and closed when dropped.
pub(super) struct Symbols {
    process: windows_sys::Win32::Foundation::HANDLE,
    ok: bool,
}

impl Symbols {
    pub(super) fn new() -> Symbols {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::System::Diagnostics::Debug::{SYMOPT_DEFERRED_LOADS, SYMOPT_LOAD_LINES, SymInitializeW, SymSetOptions};
        // SAFETY: this process's pseudo-handle; dbghelp finds its modules and their PDBs itself.
        unsafe {
            let process = windows_sys::Win32::System::Threading::GetCurrentProcess();
            SymSetOptions(SYMOPT_LOAD_LINES | SYMOPT_DEFERRED_LOADS);
            // The exe's own folder (a copied exe with its PDB beside it), then the path the linker
            // wrote. A process std's backtrace already set up answers false and still resolves.
            let dir: Vec<u16> = std::env::current_exe().ok().and_then(|e| e.parent().map(|d| d.as_os_str().encode_wide().chain([0]).collect())).unwrap_or_else(|| vec![0]);
            let ok = SymInitializeW(process, dir.as_ptr(), 1) != 0 || std::io::Error::last_os_error().raw_os_error() == Some(87);
            Symbols { process, ok }
        }
    }

    /// The innermost frames in the app's or Rune's code (at most four), as `crate/src/file.rs:line`.
    pub(super) fn sites(&self, frames: &[*mut c_void]) -> Vec<String> {
        use windows_sys::Win32::System::Diagnostics::Debug::{IMAGEHLP_LINEW64, SymGetLineFromAddrW64};
        if !self.ok {
            return Vec::new();
        }
        let mut out = Vec::new();
        for &pc in frames {
            // SAFETY: an IMAGEHLP_LINEW64 with its size set, filled by dbghelp for address `pc - 1`
            // (inside the call, not after it); its FileName lives until the next dbghelp call.
            let (file, line) = unsafe {
                let mut info: IMAGEHLP_LINEW64 = std::mem::zeroed();
                info.SizeOfStruct = std::mem::size_of::<IMAGEHLP_LINEW64>() as u32;
                let mut displacement = 0u32;
                if SymGetLineFromAddrW64(self.process, (pc.addr() as u64).saturating_sub(1), &raw mut displacement, &raw mut info) == 0 || info.FileName.is_null() {
                    continue;
                }
                let len = (0..).take_while(|&i| *info.FileName.add(i) != 0).count();
                (String::from_utf16_lossy(std::slice::from_raw_parts(info.FileName, len)), info.LineNumber)
            };
            let ours = (file.contains(r"apps\desktop\src") || file.contains(r"\crates\") || file.contains(r"anomalyco\rune") || file.contains("rune-") && file.contains(r"\checkouts\"))
                && !(file.ends_with("launch\\io_trace.rs") || file.contains("launch\\io_trace\\") || file.ends_with("launch/io_trace.rs") || file.contains("launch/io_trace/"));
            if ours {
                let short = file.rsplit_once(r"\src\").map_or_else(|| file.clone(), |(head, tail)| format!("{}/src/{}", head.rsplit('\\').next().unwrap_or(""), tail.replace('\\', "/")));
                out.push(format!("{short}:{line}"));
                if out.len() == 4 {
                    break;
                }
            }
        }
        out
    }
}

impl Drop for Symbols {
    fn drop(&mut self) {
        // SAFETY: the handle `new` initialised.
        unsafe { windows_sys::Win32::System::Diagnostics::Debug::SymCleanup(self.process) };
    }
}
