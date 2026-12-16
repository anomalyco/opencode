//! The exe of a packaged Windows build: it loads the app, a library beside it, and runs it.
//!
//! Why the app is not in the exe. Windows Defender checks an exe it has not seen inside
//! `CreateProcess`, before the process exists, on its own CPU: about 0.5 s plus 30-36 ms per MiB
//! of the file (6,451 ms for the signed 163 MiB exe of dev-479; 5,157-6,939 ms for a 160 MiB
//! stand-in, 472-613 ms for one of 64 KiB). Every new build is a file it has not seen, so a
//! person who unpacks a build and starts it waited that long for the process to exist. Windows
//! does not check a library that way: a never-seen 160 MiB library loads in 137-220 ms with none
//! of Defender's CPU. A small exe that loads a 160 MiB library ran to its exit in 544-1,613 ms
//! where one 160 MiB exe took 5,563-6,987 ms (a folder Defender scans, new files every trial; the
//! pull request that added this file has the table).
//!
//! This exe is the same bytes in every build of a channel (`build.rs`), so Defender has seen a
//! new build's exe already on a machine that ran an earlier one: 25-48 ms where a never-seen
//! small exe took 391-1,654 ms.
//!
//! The library is this file's own path with `.dll` for `.exe`: `opencode-desktop.dll` beside
//! `opencode-desktop.exe` in an install, and the same for a copy under another name (the
//! uninstaller's in the temp folder, which the app copies with its library).
//!
//! An update's helper (`opencode-update-helper-*.exe` / `rune-update-helper-*.exe`) is a hard
//! link to the staged version's exe in the updates folder, started with
//! `--apply-update ... --staged <folder>`. Before loading the companion library, the helper
//! verifies `<staged>\opencode-desktop.dll`, skips work when `library` already shares the same
//! non-zero Win32 file identity, and otherwise stages into an exclusively created temp sibling
//! before atomically replacing `library` via `MoveFileExW(MOVEFILE_REPLACE_EXISTING)` — failing
//! closed rather than loading a stale DLL or ever touching an installed `opencode-desktop.dll`.

#[cfg(windows)]
#[path = "../../desktop/src/workspace/servers/sidecar/trampoline.rs"]
mod trampoline;

fn main() {
    #[cfg(windows)]
    {
        trampoline::run_if_asked();
        std::process::exit(thin::run());
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod thin {
    use std::ffi::c_void;
    use std::fs::{File, OpenOptions};
    use std::io::ErrorKind;
    use std::os::windows::ffi::OsStrExt as _;
    use std::os::windows::io::AsRawHandle as _;
    use std::path::{Path, PathBuf};

    /// The library's name in an install folder (`apps/installer/scripts/package.ps1`).
    const LIBRARY: &str = "opencode-desktop.dll";
    /// The library's one export (`apps/desktop-library/src/lib.rs`).
    const ENTRY: &[u8] = b"opencode_desktop_run\0";
    const HELPER_PREFIXES: &[&str] = &["opencode-update-helper-", "rune-update-helper-"];
    const STD_ERROR_HANDLE: u32 = -12i32 as u32;
    const FILE_TYPE_DISK: u32 = 1;
    const FILE_TYPE_CHAR: u32 = 2;
    const FILE_TYPE_PIPE: u32 = 3;
    const MB_ICONERROR: u32 = 0x10;
    const MOVEFILE_REPLACE_EXISTING: u32 = 0x1;

    #[repr(C)]
    #[derive(Default)]
    struct FileTime {
        low: u32,
        high: u32,
    }

    #[repr(C)]
    #[derive(Default)]
    struct ByHandleFileInformation {
        file_attributes: u32,
        creation_time: FileTime,
        last_access_time: FileTime,
        last_write_time: FileTime,
        volume_serial_number: u32,
        file_size_high: u32,
        file_size_low: u32,
        number_of_links: u32,
        file_index_high: u32,
        file_index_low: u32,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LoadLibraryW(name: *const u16) -> *mut c_void;
        fn GetProcAddress(module: *mut c_void, name: *const u8) -> *mut c_void;
        fn GetStdHandle(which: u32) -> *mut c_void;
        fn GetFileType(file: *mut c_void) -> u32;
        fn GetConsoleMode(console_handle: *mut c_void, mode: *mut u32) -> i32;
        fn GetFileInformationByHandle(file: *mut c_void, info: *mut ByHandleFileInformation)
        -> i32;
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }

    fn wide(text: &std::ffi::OsStr) -> Vec<u16> {
        text.encode_wide().chain([0]).collect()
    }

    fn load(path: &Path) -> Option<*mut c_void> {
        // SAFETY: a NUL-terminated path. The library stays loaded for the life of the process.
        let module = unsafe { LoadLibraryW(wide(path.as_os_str()).as_ptr()) };
        (!module.is_null()).then_some(module)
    }

    fn is_update_helper_exe(exe: &Path) -> bool {
        let Some(stem) = exe.file_stem().and_then(|s| s.to_str()) else {
            return false;
        };
        HELPER_PREFIXES.iter().any(|prefix| {
            stem.len() > prefix.len()
                && stem.is_char_boundary(prefix.len())
                && stem[..prefix.len()].eq_ignore_ascii_case(prefix)
        })
    }

    fn file_identity(path: &Path) -> Option<(u32, u32, u32)> {
        let file = File::open(path).ok()?;
        let mut info = ByHandleFileInformation::default();
        // SAFETY: `file` is an open OS handle and `info` is a valid writable struct.
        let ok = unsafe { GetFileInformationByHandle(file.as_raw_handle().cast(), &raw mut info) };
        (ok != 0 && (info.file_index_high != 0 || info.file_index_low != 0)).then_some((
            info.volume_serial_number,
            info.file_index_high,
            info.file_index_low,
        ))
    }

    fn same_file(a: &Path, b: &Path) -> bool {
        matches!((file_identity(a), file_identity(b)), (Some(id_a), Some(id_b)) if id_a == id_b)
    }

    fn move_replace(src: &Path, dst: &Path) -> std::io::Result<()> {
        let src_w = wide(src.as_os_str());
        let dst_w = wide(dst.as_os_str());
        // SAFETY: both paths are NUL-terminated UTF-16 buffers outliving the Win32 call.
        let ok = unsafe { MoveFileExW(src_w.as_ptr(), dst_w.as_ptr(), MOVEFILE_REPLACE_EXISTING) };
        if ok != 0 {
            Ok(())
        } else {
            Err(std::io::Error::last_os_error())
        }
    }

    fn copy_exclusive(src: &Path, dst: &Path) -> std::io::Result<()> {
        let mut input = File::open(src)?;
        let mut output = OpenOptions::new().write(true).create_new(true).open(dst)?;
        std::io::copy(&mut input, &mut output)?;
        output.sync_data()?;
        Ok(())
    }

    fn stage_unique_temp(staged: &Path, parent: &Path, name: &str) -> Result<PathBuf, String> {
        let pid = std::process::id();
        for attempt in 0u32..64 {
            let temp = parent.join(format!("{name}.tmp-{pid}-{attempt}"));
            match std::fs::hard_link(staged, &temp) {
                Ok(()) => return Ok(temp),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(_) => {}
            }
            match copy_exclusive(staged, &temp) {
                Ok(()) => return Ok(temp),
                Err(e) if e.kind() == ErrorKind::AlreadyExists => continue,
                Err(err) => {
                    std::fs::remove_file(&temp).ok();
                    return Err(format!("staging {} failed: {err}", staged.display()));
                }
            }
        }
        Err("could not allocate unique temp sibling for helper library".to_owned())
    }

    pub fn run() -> i32 {
        let Ok(exe) = std::env::current_exe() else {
            return fail("Windows did not say where this program is.");
        };
        let library = exe.with_extension("dll");
        let is_apply = std::env::args_os()
            .nth(1)
            .is_some_and(|a| a == "--apply-update");
        if is_apply
            && is_update_helper_exe(&exe)
            && let Err(why) = refresh_staged_library(&library)
        {
            return fail(&format!(
                "could not prepare update helper library {}: {why}",
                library.display()
            ));
        }
        let Some(module) = load(&library) else {
            return fail(&format!(
                "{} is missing or could not be loaded ({}). Install the app again.",
                library.display(),
                std::io::Error::last_os_error()
            ));
        };
        // SAFETY: `module` is loaded and the name is NUL-terminated.
        let entry = unsafe { GetProcAddress(module, ENTRY.as_ptr()) };
        if entry.is_null() {
            return fail(&format!(
                "{} is not this app's library. Install the app again.",
                library.display()
            ));
        }
        // SAFETY: the export is `extern "C" fn() -> i32` (apps/desktop-library/src/lib.rs).
        let entry: extern "C" fn() -> i32 = unsafe { std::mem::transmute(entry) };
        entry()
    }

    /// Validates `--staged <dir>\opencode-desktop.dll`, skips work if `library` already shares
    /// its exact non-zero Win32 file identity, and otherwise stages into an exclusively created
    /// temp sibling before atomically replacing `library` via `MoveFileExW`.
    fn refresh_staged_library(library: &Path) -> Result<(), String> {
        let mut args = std::env::args_os().skip(1);
        if args.next().as_deref() != Some(std::ffi::OsStr::new("--apply-update")) {
            return Err("missing --apply-update argument".to_owned());
        }
        let mut own = args.take_while(|a| a != "--");
        own.find(|a| a == "--staged")
            .ok_or_else(|| "missing --staged argument".to_owned())?;
        let staged_dir = own
            .next()
            .filter(|s| !s.is_empty())
            .ok_or_else(|| "--staged requires a directory".to_owned())?;
        let staged = PathBuf::from(staged_dir).join(LIBRARY);
        if !staged.is_file() {
            return Err(format!("staged library {} is missing", staged.display()));
        }
        if same_file(&staged, library) {
            return Ok(());
        }
        let parent = library
            .parent()
            .ok_or_else(|| "helper library path has no parent directory".to_owned())?;
        let name = library
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or(LIBRARY);
        let temp = stage_unique_temp(&staged, parent, name)?;
        if let Err(err) = move_replace(&temp, library) {
            std::fs::remove_file(&temp).ok();
            return Err(format!("replacing {} failed: {err}", library.display()));
        }
        Ok(())
    }

    /// Says why the app can't start: on the error stream when the starter gave one (a terminal, a
    /// script), in a message box when a person started it from the shell.
    fn fail(message: &str) -> i32 {
        // SAFETY: asks for this process's own handle.
        let stream = unsafe { GetStdHandle(STD_ERROR_HANDLE) };
        let visible_stderr = !stream.is_null() && stream as isize != -1 && {
            // SAFETY: `stream` is a non-null, non-INVALID_HANDLE_VALUE handle owned by this process.
            match unsafe { GetFileType(stream) } {
                FILE_TYPE_PIPE | FILE_TYPE_DISK => true,
                FILE_TYPE_CHAR => {
                    let mut mode = 0u32;
                    // SAFETY: nonzero only for a real console handle (false for `\\.\NUL`).
                    unsafe { GetConsoleMode(stream, &raw mut mode) != 0 }
                }
                _ => false,
            }
        };
        if visible_stderr
            && std::io::Write::write_fmt(
                &mut std::io::stderr(),
                format_args!("opencode-desktop: {message}\n"),
            )
            .is_ok()
        {
            return 1;
        }
        // SAFETY: user32 by its system name, and `MessageBoxW` by its name and documented
        // signature; both strings are NUL-terminated and live through the call.
        unsafe {
            let user32 = LoadLibraryW(wide("user32.dll".as_ref()).as_ptr());
            let show = if user32.is_null() {
                std::ptr::null_mut()
            } else {
                GetProcAddress(user32, c"MessageBoxW".as_ptr().cast())
            };
            if !show.is_null() {
                let show: extern "system" fn(*mut c_void, *const u16, *const u16, u32) -> i32 =
                    std::mem::transmute(show);
                show(
                    std::ptr::null_mut(),
                    wide(message.as_ref()).as_ptr(),
                    wide("OpenCode".as_ref()).as_ptr(),
                    MB_ICONERROR,
                );
            }
        }
        1
    }
}
