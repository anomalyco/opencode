//! OS-specific shared-memory allocation, sealing, handle duplication, and raw-pointer I/O for
//! host-owned software OSR frame slots (Wave C5.2).

#[cfg(unix)]
use std::collections::HashMap;
#[cfg(unix)]
use std::os::fd::OwnedFd;
#[cfg(unix)]
use std::sync::{Arc, Mutex};

/// Pending `SCM_RIGHTS` descriptors staged for `rune-browser-tx`, keyed by `(tab_id, generation)`.
#[cfg(unix)]
pub(in super::super) type PendingGrantFds = Arc<Mutex<HashMap<(u64, u64), Vec<OwnedFd>>>>;

/// Writes `line` to `stream` with `fds` attached to byte 0 via `SCM_RIGHTS`.
#[cfg(unix)]
#[allow(unsafe_code)]
pub(in super::super) fn write_with_fds(
    stream: &super::super::UnixStream,
    line: &[u8],
    fds: &[OwnedFd],
) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd;
    if fds.is_empty() || line.is_empty() {
        return (&*stream).write_all(line);
    }
    let raw: Vec<i32> = fds.iter().map(AsRawFd::as_raw_fd).collect();
    let bytes = std::mem::size_of_val(raw.as_slice());
    // SAFETY: `CMSG_SPACE` is a pure size calculation; `u64` storage satisfies `cmsghdr` alignment.
    let space = unsafe { libc::CMSG_SPACE(bytes as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec { iov_base: line.as_ptr() as *mut _, iov_len: line.len() };
    // SAFETY: zeroed `msghdr` is valid before setting its pointers.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    #[cfg(target_os = "linux")]
    let flags = libc::MSG_NOSIGNAL;
    #[cfg(not(target_os = "linux"))]
    let flags = 0;
    // SAFETY: `control` holds `CMSG_SPACE(bytes)`, so the first header and `bytes` payload fit.
    unsafe {
        let header = libc::CMSG_FIRSTHDR(&msg);
        if header.is_null() {
            return Err(std::io::Error::other("null cmsghdr"));
        }
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
        std::ptr::copy_nonoverlapping(raw.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), bytes);
    }
    let sent = loop {
        // SAFETY: `iov` and `control` remain live for the duration of `sendmsg`.
        let n = unsafe { libc::sendmsg(stream.as_raw_fd(), &msg, flags) };
        if n >= 0 {
            break n as usize;
        }
        let err = std::io::Error::last_os_error();
        if err.kind() != std::io::ErrorKind::Interrupted {
            return Err(err);
        }
    };
    if sent == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::WriteZero, "sendmsg wrote 0 bytes"));
    }
    (&*stream).write_all(&line[sent..])
}

#[cfg(unix)]
fn ftruncate_all(fd: i32, len: usize) -> bool {
    let Ok(size) = libc::off_t::try_from(len) else { return false };
    loop {
        // SAFETY: `fd` is a valid owned shared-memory descriptor.
        #[allow(unsafe_code)]
        let rc = unsafe { libc::ftruncate(fd, size) };
        if rc == 0 {
            return true;
        }
        if std::io::Error::last_os_error().kind() != std::io::ErrorKind::Interrupted {
            return false;
        }
    }
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn create_unlinked_posix_shm(len: usize) -> Option<OwnedFd> {
    use ring::rand::{SecureRandom, SystemRandom};
    use std::os::fd::{AsRawFd, FromRawFd};
    use std::sync::atomic::{AtomicU64, Ordering};

    static SHM_SEQ: AtomicU64 = AtomicU64::new(1);
    let rng = SystemRandom::new();
    let pid = std::process::id();
    for _ in 0..4 {
        let mut rand_bytes = [0u8; 4];
        rng.fill(&mut rand_bytes).ok()?;
        let seq = (SHM_SEQ.fetch_add(1, Ordering::Relaxed) & 0xFFFF) as u16;
        // 24 ASCII bytes + NUL (25 bytes total), strictly below macOS 31-byte POSIX shm name limit.
        let name = format!("/ocb{pid:08x}{:08x}{seq:04x}\0", u32::from_le_bytes(rand_bytes));
        #[cfg(target_os = "macos")]
        // SAFETY: `name` is NUL-terminated; variadic `mode` promoted to `c_uint` per macOS ABI.
        let raw = unsafe {
            libc::shm_open(
                name.as_ptr().cast(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::c_uint,
            )
        };
        #[cfg(not(target_os = "macos"))]
        // SAFETY: `name` is NUL-terminated; `mode` matches `libc::mode_t`.
        let raw = unsafe {
            libc::shm_open(
                name.as_ptr().cast(),
                libc::O_CREAT | libc::O_EXCL | libc::O_RDWR,
                0o600 as libc::mode_t,
            )
        };
        if raw < 0 {
            if std::io::Error::last_os_error().raw_os_error() == Some(libc::EEXIST) {
                continue;
            }
            return None;
        }
        // Wrap immediately so any subsequent error closes `fd` cleanly.
        // SAFETY: `raw >= 0` is a freshly opened descriptor owned by this caller.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        // Unlink immediately and enforce `FD_CLOEXEC`; fail closed if either fails so no named
        // SHM object can linger in the namespace or leak across `exec`.
        // SAFETY: `name` is NUL-terminated and was just created above; `fd` is owned and live.
        let unlinked = unsafe { libc::shm_unlink(name.as_ptr().cast()) } == 0;
        // SAFETY: `fd` is a valid owned descriptor.
        let cloexec = unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_SETFD, libc::FD_CLOEXEC) } == 0;
        if !unlinked || !cloexec {
            return None;
        }
        if !ftruncate_all(fd.as_raw_fd(), len) {
            return None;
        }
        return Some(fd);
    }
    None
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn create_unix_shm_fd(len: usize) -> Option<OwnedFd> {
    use std::os::fd::{AsRawFd, FromRawFd};
    // SAFETY: NUL-terminated name and valid `MFD_CLOEXEC | MFD_ALLOW_SEALING` flags.
    let raw = unsafe {
        libc::memfd_create(
            c"oc-browser-cpu".as_ptr(),
            libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
        )
    };
    if raw >= 0 {
        // SAFETY: `raw` is a freshly created anonymous memfd owned by this caller.
        let fd = unsafe { OwnedFd::from_raw_fd(raw) };
        if !ftruncate_all(fd.as_raw_fd(), len) {
            return None;
        }
        // Seal size before sharing so the peer can never shrink the mapping and trigger `SIGBUS`,
        // nor grow it or add further seals (such as `F_SEAL_WRITE`).
        let seals = libc::F_SEAL_SHRINK | libc::F_SEAL_GROW | libc::F_SEAL_SEAL;
        // SAFETY: `fd` was created with `MFD_ALLOW_SEALING` and sized above.
        if unsafe { libc::fcntl(fd.as_raw_fd(), libc::F_ADD_SEALS, seals) } != 0 {
            return None;
        }
        return Some(fd);
    }
    if std::io::Error::last_os_error().raw_os_error() == Some(libc::ENOSYS) {
        return create_unlinked_posix_shm(len);
    }
    None
}

#[cfg(all(unix, not(target_os = "linux")))]
fn create_unix_shm_fd(len: usize) -> Option<OwnedFd> {
    create_unlinked_posix_shm(len)
}

#[cfg(windows)]
pub(in super::super) struct WinOwnedHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
#[allow(unsafe_code)]
// SAFETY: Win32 section/process handles are process-wide kernel objects safe to move across threads.
unsafe impl Send for WinOwnedHandle {}

#[cfg(windows)]
impl Drop for WinOwnedHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned Win32 handle from `CreateFileMappingW` or `OpenProcess`.
        unsafe {
            windows::Win32::Foundation::CloseHandle(self.0).ok();
        }
    }
}

/// Queries the kernel-verified peer PID of a connected Windows `AF_UNIX` socket.
#[cfg(windows)]
#[allow(unsafe_code)]
fn socket_peer_pid(stream: &super::super::UnixStream) -> Option<u32> {
    use std::os::windows::io::AsRawSocket;
    use windows::Win32::Networking::WinSock::{SIO_AF_UNIX_GETPEERPID, SOCKET, WSAIoctl};

    let mut peer_pid: u32 = 0;
    let mut returned: u32 = 0;
    // SAFETY: `stream` owns a connected AF_UNIX socket; `peer_pid` and `returned` are valid
    // writable stack outputs for `SIO_AF_UNIX_GETPEERPID`.
    let rc = unsafe {
        WSAIoctl(
            SOCKET(stream.as_raw_socket() as usize),
            SIO_AF_UNIX_GETPEERPID,
            None,
            0,
            Some((&raw mut peer_pid).cast()),
            std::mem::size_of::<u32>() as u32,
            &raw mut returned,
            None,
            None,
        )
    };
    (rc == 0 && returned == std::mem::size_of::<u32>() as u32 && peer_pid != 0).then_some(peer_pid)
}

/// Resolves and opens a `PROCESS_DUP_HANDLE` handle to the OS-verified sidecar engine process
/// (strictly from the host's own spawned child PID and/or `SIO_AF_UNIX_GETPEERPID`, never from
/// peer-reported JSON). Returns `None` when the peer PID cannot be OS-verified, causing SHM to
/// stay disabled and fall back cleanly to base64.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(in super::super) fn resolve_verified_peer_process(
    stream: &super::super::UnixStream,
    spawned_pid: Option<u32>,
) -> Option<WinOwnedHandle> {
    use windows::Win32::System::Threading::{OpenProcess, PROCESS_DUP_HANDLE};

    let verified_pid = match (spawned_pid, socket_peer_pid(stream)) {
        (Some(spawned), Some(sock)) if spawned == sock => spawned,
        (Some(_), Some(_)) => return None,
        (Some(spawned), None) => spawned,
        (None, Some(sock)) => sock,
        (None, None) => return None,
    };
    if verified_pid == 0 || verified_pid == std::process::id() {
        return None;
    }
    // SAFETY: `verified_pid` is OS-verified (live spawned child or kernel socket peer); wrapped
    // immediately in `WinOwnedHandle` to hold the process object across the connection lifetime.
    let raw = unsafe { OpenProcess(PROCESS_DUP_HANDLE, false, verified_pid) }.ok()?;
    if raw.is_invalid() || raw.0.is_null() {
        return None;
    }
    Some(WinOwnedHandle(raw))
}

#[cfg(unix)]
pub(super) struct HostShmSlot {
    fd: OwnedFd,
    ptr: *const u8,
    len: usize,
}

#[cfg(windows)]
pub(super) struct HostShmSlot {
    handle: WinOwnedHandle,
    ptr: *const u8,
    len: usize,
}

#[allow(unsafe_code)]
// SAFETY: accessed only under `Mutex<CpuSlotsState>`; mapped views are process-wide.
unsafe impl Send for HostShmSlot {}

/// Copies `dst.len()` bytes from cross-process shared memory at `src` into owned `dst` using raw
/// volatile loads (`*const u8` / aligned `*const u64`), never forming a `&[u8]` over shared memory.
///
/// # Safety
/// `src` must be valid for reads of `dst.len()` bytes within the mapped shared-memory region.
#[allow(unsafe_code)]
unsafe fn copy_from_shm(src: *const u8, dst: &mut [u8]) {
    const WORD_ALIGN: usize = std::mem::align_of::<u64>();
    let len = dst.len();
    let mut i = 0usize;
    let mut s = src;
    let mut d = dst.as_mut_ptr();
    while i < len && (s as usize) & (WORD_ALIGN - 1) != 0 {
        // SAFETY: `i < len`, within both verified SHM bounds and owned `dst`.
        unsafe {
            d.write(s.read_volatile());
            s = s.add(1);
            d = d.add(1);
        }
        i += 1;
    }
    while len - i >= 8 {
        // SAFETY: `s` is `u64`-aligned with >= 8 bytes in verified SHM bounds; `d` has >= 8 bytes.
        unsafe {
            let word = s.cast::<u64>().read_volatile();
            d.cast::<u64>().write_unaligned(word);
            s = s.add(8);
            d = d.add(8);
        }
        i += 8;
    }
    while i < len {
        // SAFETY: `i < len`, within both verified SHM bounds and owned `dst`.
        unsafe {
            d.write(s.read_volatile());
            s = s.add(1);
            d = d.add(1);
        }
        i += 1;
    }
}

impl HostShmSlot {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    pub(super) fn alloc(len: usize) -> Option<Self> {
        use std::os::fd::AsRawFd;
        let fd = create_unix_shm_fd(len)?;
        // SAFETY: `fd` was sized to `len` (and sealed on Linux); mapped read-only on the host and
        // unmapped in `Drop`.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                len,
                libc::PROT_READ,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return None;
        }
        Some(Self { fd, ptr: raw.cast::<u8>(), len })
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    pub(super) fn alloc(len: usize) -> Option<Self> {
        use windows::Win32::Foundation::INVALID_HANDLE_VALUE;
        use windows::Win32::System::Memory::{
            CreateFileMappingW, FILE_MAP_READ, MapViewOfFile, PAGE_READWRITE,
        };
        use windows::core::PCWSTR;
        let size_u64 = u64::try_from(len).ok()?;
        let high = (size_u64 >> 32) as u32;
        let low = size_u64 as u32;
        // Unnamed pagefile-backed section: inaccessible by name from any other process.
        // SAFETY: anonymous mapping (`PCWSTR::null()`) with validated non-zero size.
        let raw_handle = unsafe {
            CreateFileMappingW(INVALID_HANDLE_VALUE, None, PAGE_READWRITE, high, low, PCWSTR::null())
        }
        .ok()?;
        let handle = WinOwnedHandle(raw_handle);
        // SAFETY: `handle.0` is a live section of `len` bytes; mapped read-only on the host and
        // unmapped in `Drop`.
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_READ, 0, 0, len) };
        if view.Value.is_null() {
            return None;
        }
        Some(Self { handle, ptr: view.Value.cast::<u8>(), len })
    }

    #[cfg(unix)]
    pub(super) fn try_clone_fd(&self) -> std::io::Result<OwnedFd> {
        self.fd.try_clone()
    }

    pub(super) fn len(&self) -> usize {
        self.len
    }

    /// Reads `dst.len()` bytes starting at `offset` from the shared-memory mapping into owned `dst`
    /// without creating any Rust `&[u8]` reference to cross-process shared memory.
    #[allow(unsafe_code)]
    pub(super) fn read_span(&self, offset: usize, dst: &mut [u8]) -> bool {
        let Some(end) = offset.checked_add(dst.len()) else { return false };
        if end > self.len {
            return false;
        }
        // SAFETY: `offset + dst.len() <= self.len` and `self.ptr` points to a live mapping of
        // `self.len` bytes; `copy_from_shm` performs strictly raw volatile loads.
        unsafe {
            copy_from_shm(self.ptr.add(offset), dst);
        }
        true
    }
}

impl Drop for HostShmSlot {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: `self.ptr` and `self.len` came from `libc::mmap` in `alloc`.
        unsafe {
            libc::munmap(self.ptr as *mut libc::c_void, self.len);
        }
        #[cfg(windows)]
        // SAFETY: `self.ptr` came from `MapViewOfFile` in `alloc`.
        unsafe {
            use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr as *mut std::ffi::c_void }).ok();
        }
    }
}

/// Duplicates local Windows section handles specifically into the OS-verified `target` process
/// handle. On partial failure, closes any handles already duplicated into the target process.
#[cfg(windows)]
#[allow(unsafe_code)]
pub(super) fn duplicate_handles_for_engine(
    target: &WinOwnedHandle,
    slots: &[HostShmSlot],
) -> Option<Vec<u64>> {
    use windows::Win32::Foundation::{
        DUPLICATE_CLOSE_SOURCE, DUPLICATE_HANDLE_OPTIONS, DuplicateHandle, HANDLE,
    };
    use windows::Win32::System::Memory::{FILE_MAP_READ, FILE_MAP_WRITE};
    use windows::Win32::System::Threading::GetCurrentProcess;

    // SAFETY: pseudo-handle of the current process.
    let current = unsafe { GetCurrentProcess() };
    let access = (FILE_MAP_READ | FILE_MAP_WRITE).0;
    let mut remote_handles: Vec<HANDLE> = Vec::with_capacity(slots.len());
    for slot in slots {
        let mut remote = HANDLE::default();
        // SAFETY: `slot.handle.0` is an owned section handle and `target.0` is the OS-verified
        // live sidecar process handle opened with `PROCESS_DUP_HANDLE`.
        if unsafe {
            DuplicateHandle(
                current,
                slot.handle.0,
                target.0,
                &mut remote,
                access,
                false,
                DUPLICATE_HANDLE_OPTIONS(0),
            )
        }
        .is_err()
            || remote.is_invalid()
        {
            for prev in remote_handles {
                // SAFETY: closes already-duplicated handle in `target.0` on partial failure.
                unsafe {
                    DuplicateHandle(
                        target.0,
                        prev,
                        HANDLE::default(),
                        std::ptr::null_mut(),
                        0,
                        false,
                        DUPLICATE_CLOSE_SOURCE,
                    )
                    .ok();
                }
            }
            return None;
        }
        remote_handles.push(remote);
    }
    Some(remote_handles.into_iter().map(|h| h.0 as usize as u64).collect())
}
