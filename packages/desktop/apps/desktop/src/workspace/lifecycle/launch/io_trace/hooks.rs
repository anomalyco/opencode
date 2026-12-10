//! The import-table wrappers that record each call, and the DLL load notification.

use std::cell::Cell;
use std::ffi::c_void;
use std::sync::atomic::{AtomicPtr, Ordering};

use rune::time::Instant;

use super::{BUSY, BusyGuard, Name, READ_BYTES, READ_CALLS, record, traced};

const INVALID: isize = -1;

macro_rules! original {
    ($slot:ident, $ty:ty) => {
        // SAFETY: the slot holds the import's unpatched IAT function pointer of type `$ty`.
        unsafe { std::mem::transmute::<*mut c_void, $ty>($slot.load(Ordering::Relaxed)) }
    };
}

static CREATE_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateFileW = unsafe extern "system" fn(*const u16, u32, u32, *const c_void, u32, u32, *mut c_void) -> isize;
unsafe extern "system" fn create_file_w(name: *const u16, access: u32, share: u32, sa: *const c_void, disposition: u32, flags: u32, template: *mut c_void) -> isize {
    let real = original!(CREATE_FILE_W, CreateFileW);
    // SAFETY: the arguments go to the real CreateFileW unchanged.
    traced(|| unsafe { real(name, access, share, sa, disposition, flags, template) }, |&h, t| {
        let op = if disposition == 1 || disposition == 2 || disposition == 4 { "file.create" } else { "file.open" };
        // SAFETY: `name` is CreateFileW's NUL-terminated path.
        record(op, Name::Wide(name), t, h != INVALID);
    })
}

static GET_FILE_ATTRIBUTES_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetFileAttributesExW = unsafe extern "system" fn(*const u16, i32, *mut c_void) -> i32;
unsafe extern "system" fn get_file_attributes_ex_w(name: *const u16, level: i32, info: *mut c_void) -> i32 {
    let real = original!(GET_FILE_ATTRIBUTES_EX_W, GetFileAttributesExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, level, info) }, |&ok, t| record("file.stat", Name::Wide(name), t, ok != 0))
}

static GET_FILE_ATTRIBUTES_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetFileAttributesW = unsafe extern "system" fn(*const u16) -> u32;
unsafe extern "system" fn get_file_attributes_w(name: *const u16) -> u32 {
    let real = original!(GET_FILE_ATTRIBUTES_W, GetFileAttributesW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name) }, |&a, t| record("file.stat", Name::Wide(name), t, a != u32::MAX))
}

static FIND_FIRST_FILE_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type FindFirstFileExW = unsafe extern "system" fn(*const u16, i32, *mut c_void, i32, *const c_void, u32) -> isize;
unsafe extern "system" fn find_first_file_ex_w(name: *const u16, level: i32, data: *mut c_void, search: i32, filter: *const c_void, flags: u32) -> isize {
    let real = original!(FIND_FIRST_FILE_EX_W, FindFirstFileExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, level, data, search, filter, flags) }, |&h, t| record("dir.scan", Name::Wide(name), t, h != INVALID))
}

static FIND_FIRST_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type FindFirstFileW = unsafe extern "system" fn(*const u16, *mut c_void) -> isize;
unsafe extern "system" fn find_first_file_w(name: *const u16, data: *mut c_void) -> isize {
    let real = original!(FIND_FIRST_FILE_W, FindFirstFileW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, data) }, |&h, t| record("dir.scan", Name::Wide(name), t, h != INVALID))
}

static DELETE_FILE_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type DeleteFileW = unsafe extern "system" fn(*const u16) -> i32;
unsafe extern "system" fn delete_file_w(name: *const u16) -> i32 {
    let real = original!(DELETE_FILE_W, DeleteFileW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name) }, |&ok, t| record("file.delete", Name::Wide(name), t, ok != 0))
}

static MOVE_FILE_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type MoveFileExW = unsafe extern "system" fn(*const u16, *const u16, u32) -> i32;
unsafe extern "system" fn move_file_ex_w(from: *const u16, to: *const u16, flags: u32) -> i32 {
    let real = original!(MOVE_FILE_EX_W, MoveFileExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(from, to, flags) }, |&ok, t| record("file.rename", Name::Rename(from, to), t, ok != 0))
}

static CREATE_DIRECTORY_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateDirectoryW = unsafe extern "system" fn(*const u16, *const c_void) -> i32;
unsafe extern "system" fn create_directory_w(name: *const u16, sa: *const c_void) -> i32 {
    let real = original!(CREATE_DIRECTORY_W, CreateDirectoryW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, sa) }, |&ok, t| record("dir.create", Name::Wide(name), t, ok != 0))
}

static READ_FILE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type ReadFile = unsafe extern "system" fn(isize, *mut c_void, u32, *mut u32, *mut c_void) -> i32;
unsafe extern "system" fn read_file(h: isize, buf: *mut c_void, len: u32, read: *mut u32, ov: *mut c_void) -> i32 {
    let real = original!(READ_FILE, ReadFile);
    if BUSY.with(Cell::get) {
        // SAFETY: unchanged arguments.
        return unsafe { real(h, buf, len, read, ov) };
    }
    // Reads go into the totals of the call that opened the handle, not a row each.
    // SAFETY: unchanged arguments.
    let ok = unsafe { real(h, buf, len, read, ov) };
    // SAFETY: `read` is ReadFile's out count when given.
    let n = if read.is_null() { 0 } else { unsafe { read.read_unaligned() } };
    READ_BYTES.fetch_add(n as usize, Ordering::Relaxed);
    READ_CALLS.fetch_add(1, Ordering::Relaxed);
    ok
}

static CREATE_PROCESS_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type CreateProcessW = unsafe extern "system" fn(*const u16, *mut u16, *const c_void, *const c_void, i32, u32, *const c_void, *const u16, *const c_void, *mut c_void) -> i32;
unsafe extern "system" fn create_process_w(app: *const u16, cmd: *mut u16, pa: *const c_void, ta: *const c_void, inherit: i32, flags: u32, env: *const c_void, dir: *const u16, si: *const c_void, pi: *mut c_void) -> i32 {
    let real = original!(CREATE_PROCESS_W, CreateProcessW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(app, cmd, pa, ta, inherit, flags, env, dir, si, pi) }, |&ok, t| {
        record("process.spawn", Name::Wide(if cmd.is_null() { app } else { cmd }), t, ok != 0)
    })
}

static NT_CREATE_FILE: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type NtCreateFile = unsafe extern "system" fn(*mut isize, u32, *const c_void, *mut c_void, *const i64, u32, u32, u32, u32, *const c_void, u32) -> i32;
unsafe extern "system" fn nt_create_file(h: *mut isize, access: u32, oa: *const c_void, io: *mut c_void, size: *const i64, attrs: u32, share: u32, disposition: u32, options: u32, ea: *const c_void, ea_len: u32) -> i32 {
    let real = original!(NT_CREATE_FILE, NtCreateFile);
    // SAFETY: unchanged arguments; OBJECT_ATTRIBUTES holds ObjectName at offset 16 (8 on 32-bit).
    traced(|| unsafe { real(h, access, oa, io, size, attrs, share, disposition, options, ea, ea_len) }, |&status, t| {
        let name_off = if cfg!(target_pointer_width = "64") { 16 } else { 8 };
        // SAFETY: OBJECT_ATTRIBUTES holds ObjectName (a PUNICODE_STRING); read unaligned.
        let name = if oa.is_null() { std::ptr::null() } else { unsafe { oa.cast::<u8>().add(name_off).cast::<*const c_void>().read_unaligned() } };
        record("file.open", Name::Unicode(name), t, status >= 0)
    })
}

static CONNECT: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type Connect = unsafe extern "system" fn(usize, *const u8, i32) -> i32;
unsafe extern "system" fn connect(s: usize, addr: *const u8, len: i32) -> i32 {
    let real = original!(CONNECT, Connect);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(s, addr, len) }, |&r, t| {
        // A non-blocking connect returns SOCKET_ERROR (WSAEWOULDBLOCK) while it proceeds.
        record("net.connect", Name::Socket(addr, len), t, r == 0 || r == -1)
    })
}

static GET_ADDR_INFO_EX_W: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetAddrInfoExW = unsafe extern "system" fn(*const u16, *const u16, u32, *const c_void, *const c_void, *mut *mut c_void, *const c_void, *const c_void, *const c_void, *mut isize) -> i32;
unsafe extern "system" fn get_addr_info_ex_w(name: *const u16, service: *const u16, ns: u32, id: *const c_void, hints: *const c_void, result: *mut *mut c_void, timeout: *const c_void, ov: *const c_void, done: *const c_void, handle: *mut isize) -> i32 {
    let real = original!(GET_ADDR_INFO_EX_W, GetAddrInfoExW);
    // SAFETY: unchanged arguments.
    traced(|| unsafe { real(name, service, ns, id, hints, result, timeout, ov, done, handle) }, |&r, t| record("net.resolve", Name::Wide(name), t, r == 0))
}

static GET_ADDR_INFO: AtomicPtr<c_void> = AtomicPtr::new(std::ptr::null_mut());
type GetAddrInfo = unsafe extern "system" fn(*const u8, *const u8, *const c_void, *mut *mut c_void) -> i32;
unsafe extern "system" fn get_addr_info(name: *const u8, service: *const u8, hints: *const c_void, result: *mut *mut c_void) -> i32 {
    let real = original!(GET_ADDR_INFO, GetAddrInfo);
    // SAFETY: unchanged arguments; `name` is a NUL-terminated ANSI string when given.
    traced(|| unsafe { real(name, service, hints, result) }, |&r, t| {
        record("net.resolve", Name::Ansi(name), t, r == 0)
    })
}

/// The imports wrapped: (name, slot for the original, wrapper).
fn wrappers() -> [(&'static str, &'static AtomicPtr<c_void>, *mut c_void); 14] {
    [
        ("CreateFileW", &CREATE_FILE_W, (create_file_w as CreateFileW) as *mut c_void),
        ("GetFileAttributesExW", &GET_FILE_ATTRIBUTES_EX_W, (get_file_attributes_ex_w as GetFileAttributesExW) as *mut c_void),
        ("GetFileAttributesW", &GET_FILE_ATTRIBUTES_W, (get_file_attributes_w as GetFileAttributesW) as *mut c_void),
        ("FindFirstFileExW", &FIND_FIRST_FILE_EX_W, (find_first_file_ex_w as FindFirstFileExW) as *mut c_void),
        ("FindFirstFileW", &FIND_FIRST_FILE_W, (find_first_file_w as FindFirstFileW) as *mut c_void),
        ("DeleteFileW", &DELETE_FILE_W, (delete_file_w as DeleteFileW) as *mut c_void),
        ("MoveFileExW", &MOVE_FILE_EX_W, (move_file_ex_w as MoveFileExW) as *mut c_void),
        ("CreateDirectoryW", &CREATE_DIRECTORY_W, (create_directory_w as CreateDirectoryW) as *mut c_void),
        ("ReadFile", &READ_FILE, (read_file as ReadFile) as *mut c_void),
        ("CreateProcessW", &CREATE_PROCESS_W, (create_process_w as CreateProcessW) as *mut c_void),
        ("NtCreateFile", &NT_CREATE_FILE, (nt_create_file as NtCreateFile) as *mut c_void),
        ("connect", &CONNECT, (connect as Connect) as *mut c_void),
        ("GetAddrInfoExW", &GET_ADDR_INFO_EX_W, (get_addr_info_ex_w as GetAddrInfoExW) as *mut c_void),
        ("getaddrinfo", &GET_ADDR_INFO, (get_addr_info as GetAddrInfo) as *mut c_void),
    ]
}

/// Points this module's import table entries for [`wrappers`] at the wrappers.
pub(super) unsafe fn hook_imports() {
    use windows_sys::Win32::System::Memory::{PAGE_READWRITE, VirtualProtect};
    // SAFETY: the PE image this code is in (the exe, or the app's library in a packaged build:
    // the imports the app calls through are that image's), read unaligned by its documented layout
    // (PE32+): e_lfanew at 0x3C, the import directory at optional header + 120 (NT + 24 + 120),
    // descriptors of 20 bytes, preserving pointer provenance across IAT reads and writes.
    unsafe {
        let base = super::super::image_pages::base();
        let nt = base.add(base.add(0x3c).cast::<u32>().read_unaligned() as usize);
        let import_rva = nt.add(24 + 120).cast::<u32>().read_unaligned() as usize;
        if import_rva == 0 {
            return;
        }
        let mut desc = base.add(import_rva);
        let list = wrappers();
        loop {
            let names_rva = desc.cast::<u32>().read_unaligned() as usize;
            let iat_rva = desc.add(16).cast::<u32>().read_unaligned() as usize;
            if iat_rva == 0 {
                break;
            }
            let names = base.add(if names_rva != 0 { names_rva } else { iat_rva }).cast::<u64>();
            let iat = base.add(iat_rva).cast_mut().cast::<*mut c_void>();
            let mut i = 0;
            loop {
                let entry = names.add(i).read_unaligned();
                if entry == 0 {
                    break;
                }
                if entry & (1 << 63) == 0 {
                    let name = std::ffi::CStr::from_ptr(base.add(entry as usize + 2).cast());
                    if let Some((_, slot, wrapper)) = list.iter().find(|(n, ..)| n.as_bytes() == name.to_bytes()) {
                        let at = iat.add(i);
                        let mut old = 0u32;
                        if VirtualProtect(at.cast(), std::mem::size_of::<*mut c_void>(), PAGE_READWRITE, &raw mut old) != 0 {
                            slot.store(at.read_unaligned(), Ordering::Relaxed);
                            at.write_unaligned(*wrapper);
                            VirtualProtect(at.cast(), std::mem::size_of::<*mut c_void>(), old, &raw mut old);
                        }
                    }
                }
                i += 1;
            }
            desc = desc.add(20);
        }
    }
}

/// Records every DLL the process loads (`LdrRegisterDllNotification`), whoever loads it.
pub(super) unsafe fn watch_dll_loads() {
    use windows_sys::Win32::System::LibraryLoader::{GetModuleHandleW, GetProcAddress};
    type Register = unsafe extern "system" fn(u32, unsafe extern "system" fn(u32, *const c_void, *mut c_void), *mut c_void, *mut *mut c_void) -> i32;
    unsafe extern "system" fn loaded(reason: u32, data: *const c_void, _: *mut c_void) {
        if reason != 1 {
            return;
        }
        let Some(_busy) = BusyGuard::try_enter() else {
            return;
        };
        // The loader lock is held here: `record` takes no lock and loads nothing.
        let name_off = if cfg!(target_pointer_width = "64") { 8 } else { 4 };
        // SAFETY: LDR_DLL_LOADED_NOTIFICATION_DATA: Flags, then FullDllName (PCUNICODE_STRING); read unaligned.
        let name = if data.is_null() {
            std::ptr::null()
        } else {
            unsafe { data.cast::<u8>().add(name_off).cast::<*const c_void>().read_unaligned() }
        };
        record("dll.load", Name::Unicode(name), Instant::now(), true);
    }
    // SAFETY: ntdll's documented export, looked up by name and called with its signature.
    unsafe {
        let ntdll = GetModuleHandleW(windows_sys::core::w!("ntdll.dll"));
        let Some(register) = GetProcAddress(ntdll, c"LdrRegisterDllNotification".as_ptr().cast()) else { return };
        let register: Register = std::mem::transmute(register);
        let mut cookie = std::ptr::null_mut();
        register(0, loaded, std::ptr::null_mut(), &raw mut cookie);
    }
}
