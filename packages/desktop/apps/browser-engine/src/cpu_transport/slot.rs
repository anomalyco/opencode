//! Engine-side shared-memory slot mapping and raw-pointer volatile writer (Wave C5.2).

use super::CPU_SHM_MAX_SLOT_BYTES;

/// Owned Win32 section handle received from the trusted host, always closed on drop.
#[cfg(windows)]
pub(super) struct WinHandle(windows::Win32::Foundation::HANDLE);

#[cfg(windows)]
// SAFETY: Win32 section handles are process-table kernel objects safe to move across threads.
unsafe impl Send for WinHandle {}

/// Hard cap on total Unix `SCM_RIGHTS` grant FDs held across the pending event queue.
#[cfg(unix)]
pub(crate) const MAX_QUEUED_GRANT_FDS: usize = 16;

#[cfg(unix)]
struct QueuedGrantEntry {
    ticket: u64,
    conn_id: u64,
    tab_id: u64,
    fds: Vec<std::os::fd::OwnedFd>,
}

#[cfg(unix)]
#[derive(Default)]
struct QueuedGrantFdsInner {
    next_ticket: u64,
    total_fds: usize,
    entries: std::collections::VecDeque<QueuedGrantEntry>,
}

/// Shared bounded FIFO + per-tab superseding store for Unix `SCM_RIGHTS` grant FDs awaiting
/// dispatch on the CEF main loop, capping total queued FDs at `MAX_QUEUED_GRANT_FDS`.
#[cfg(unix)]
#[derive(Default)]
pub(crate) struct QueuedGrantFds {
    inner: std::sync::Mutex<QueuedGrantFdsInner>,
}

#[cfg(unix)]
impl QueuedGrantFds {
    pub(crate) fn new() -> std::sync::Arc<Self> {
        std::sync::Arc::new(Self::default())
    }

    /// Stores `fds` for `(conn_id, tab_id)`, superseding any older unconsumed grant for the
    /// same `(conn_id, tab_id)` and evicting oldest entries so total queued FDs never exceed
    /// `MAX_QUEUED_GRANT_FDS`. Evicted/superseded FDs are dropped outside the mutex.
    pub(crate) fn insert(
        self: &std::sync::Arc<Self>,
        conn_id: u64,
        tab_id: u64,
        fds: Vec<std::os::fd::OwnedFd>,
    ) -> GrantFds {
        if fds.is_empty() || fds.len() > MAX_QUEUED_GRANT_FDS {
            drop(fds);
            return GrantFds::empty();
        }
        let mut evicted: Vec<Vec<std::os::fd::OwnedFd>> = Vec::new();
        let ticket = {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut idx = 0;
            while idx < guard.entries.len() {
                if guard.entries[idx].conn_id == conn_id && guard.entries[idx].tab_id == tab_id {
                    if let Some(old) = guard.entries.remove(idx) {
                        guard.total_fds = guard.total_fds.saturating_sub(old.fds.len());
                        evicted.push(old.fds);
                    }
                } else {
                    idx += 1;
                }
            }
            while guard.total_fds.saturating_add(fds.len()) > MAX_QUEUED_GRANT_FDS {
                let Some(old) = guard.entries.pop_front() else {
                    guard.total_fds = 0;
                    break;
                };
                guard.total_fds = guard.total_fds.saturating_sub(old.fds.len());
                evicted.push(old.fds);
            }
            guard.next_ticket = guard.next_ticket.wrapping_add(1).max(1);
            let ticket = guard.next_ticket;
            guard.total_fds = guard.total_fds.saturating_add(fds.len());
            guard.entries.push_back(QueuedGrantEntry { ticket, conn_id, tab_id, fds });
            ticket
        };
        drop(evicted);
        GrantFds { ticket, store: Some(std::sync::Arc::clone(self)) }
    }

    fn take(&self, ticket: u64) -> Vec<std::os::fd::OwnedFd> {
        let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        let pos = guard.entries.iter().position(|e| e.ticket == ticket);
        match pos.and_then(|i| guard.entries.remove(i)) {
            Some(entry) => {
                guard.total_fds = guard.total_fds.saturating_sub(entry.fds.len());
                entry.fds
            }
            None => Vec::new(),
        }
    }

    /// Drops any still-queued grant FDs belonging to a disconnected connection `conn_id`.
    pub(crate) fn clear_conn(&self, conn_id: u64) {
        let mut evicted: Vec<Vec<std::os::fd::OwnedFd>> = Vec::new();
        {
            let mut guard = self.inner.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let mut idx = 0;
            while idx < guard.entries.len() {
                if guard.entries[idx].conn_id == conn_id {
                    if let Some(old) = guard.entries.remove(idx) {
                        guard.total_fds = guard.total_fds.saturating_sub(old.fds.len());
                        evicted.push(old.fds);
                    }
                } else {
                    idx += 1;
                }
            }
        }
        drop(evicted);
    }
}

/// RAII handle for a queued Unix `CpuShmGrant`'s `OwnedFd`s; automatically frees any
/// unconsumed FDs from `QueuedGrantFds` if the event is dropped before `on_grant`.
#[cfg(unix)]
pub(crate) struct GrantFds {
    ticket: u64,
    store: Option<std::sync::Arc<QueuedGrantFds>>,
}

#[cfg(unix)]
impl GrantFds {
    pub(crate) fn empty() -> Self {
        Self { ticket: 0, store: None }
    }

    pub(crate) fn take(&mut self) -> Vec<std::os::fd::OwnedFd> {
        let Some(store) = self.store.take() else {
            return Vec::new();
        };
        store.take(self.ticket)
    }
}

#[cfg(unix)]
impl Drop for GrantFds {
    fn drop(&mut self) {
        if let Some(store) = self.store.take() {
            let fds = store.take(self.ticket);
            drop(fds);
        }
    }
}

#[cfg(windows)]
pub(super) fn is_valid_raw_handle(raw: u64) -> bool {
    usize::try_from(raw).is_ok_and(|ptr| ptr != 0 && ptr != usize::MAX && ptr != usize::MAX - 1)
}

#[cfg(windows)]
impl WinHandle {
    pub(super) fn from_raw(raw: u64) -> Option<Self> {
        let ptr = usize::try_from(raw).ok()?;
        if ptr == 0 || ptr == usize::MAX || ptr == usize::MAX - 1 {
            return None;
        }
        Some(Self(windows::Win32::Foundation::HANDLE(ptr as *mut std::ffi::c_void)))
    }
}

#[cfg(windows)]
impl Drop for WinHandle {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        // SAFETY: `self.0` is an owned non-null handle received from the trusted host.
        unsafe {
            let _ = windows::Win32::Foundation::CloseHandle(self.0);
        }
    }
}

#[cfg(unix)]
pub(super) struct EngineShmSlot {
    _fd: std::os::fd::OwnedFd,
    ptr: *mut u8,
    len: usize,
}

#[cfg(windows)]
pub(super) struct EngineShmSlot {
    _handle: WinHandle,
    ptr: *mut u8,
    len: usize,
}

// SAFETY: only accessed while holding `Mutex<TabCpuShm>`, and mapped views are process-wide.
unsafe impl Send for EngineShmSlot {}

impl EngineShmSlot {
    #[cfg(unix)]
    #[allow(unsafe_code)]
    pub(super) fn map_fd(fd: std::os::fd::OwnedFd, expected_len: usize) -> Result<Self, ()> {
        use std::os::fd::AsRawFd;
        if expected_len == 0 || expected_len > CPU_SHM_MAX_SLOT_BYTES {
            return Err(());
        }
        // SAFETY: `libc::stat` is plain C data; `fd` is a valid owned file descriptor.
        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        // SAFETY: `fd` is owned and live; `st` is valid writable storage.
        if unsafe { libc::fstat(fd.as_raw_fd(), &mut st) } != 0 {
            return Err(());
        }
        if st.st_size < 0 || (st.st_size as u64) < (expected_len as u64) {
            return Err(());
        }
        // SAFETY: `fd` is verified to have at least `expected_len` bytes; mapping is unmapped in Drop.
        let raw = unsafe {
            libc::mmap(
                std::ptr::null_mut(),
                expected_len,
                libc::PROT_READ | libc::PROT_WRITE,
                libc::MAP_SHARED,
                fd.as_raw_fd(),
                0,
            )
        };
        if raw == libc::MAP_FAILED || raw.is_null() {
            return Err(());
        }
        Ok(Self { _fd: fd, ptr: raw.cast::<u8>(), len: expected_len })
    }

    #[cfg(windows)]
    #[allow(unsafe_code)]
    pub(super) fn map_handle(handle: WinHandle, expected_len: usize) -> Result<Self, ()> {
        use windows::Win32::System::Memory::{
            FILE_MAP_READ, FILE_MAP_WRITE, MEMORY_BASIC_INFORMATION, MapViewOfFile,
            UnmapViewOfFile, VirtualQuery,
        };
        if expected_len == 0 || expected_len > CPU_SHM_MAX_SLOT_BYTES {
            return Err(());
        }
        // SAFETY: `handle.0` is an owned section handle received from the trusted host.
        let view = unsafe { MapViewOfFile(handle.0, FILE_MAP_READ | FILE_MAP_WRITE, 0, 0, expected_len) };
        if view.Value.is_null() {
            return Err(());
        }
        let mut mbi = MEMORY_BASIC_INFORMATION::default();
        // SAFETY: `view.Value` is a live mapped view address.
        let queried = unsafe {
            VirtualQuery(
                Some(view.Value),
                &mut mbi,
                std::mem::size_of::<MEMORY_BASIC_INFORMATION>(),
            )
        };
        if queried == 0 || mbi.RegionSize < expected_len {
            // SAFETY: `view` was mapped above and is not stored.
            unsafe {
                let _ = UnmapViewOfFile(view);
            }
            return Err(());
        }
        Ok(Self { _handle: handle, ptr: view.Value.cast::<u8>(), len: expected_len })
    }

    #[allow(unsafe_code)]
    fn write_span(&self, offset: usize, src: &[u8]) -> bool {
        const WORD_ALIGN: usize = std::mem::align_of::<u64>();
        let Some(end) = offset.checked_add(src.len()) else { return false };
        if end > self.len {
            return false;
        }
        let len = src.len();
        let mut i = 0usize;
        let mut s = src.as_ptr();
        // SAFETY: `offset + len <= self.len` within the live mapped shared-memory view; raw
        // volatile stores avoid forming any `&mut [u8]` reference over cross-process SHM.
        let mut d = unsafe { self.ptr.add(offset) };
        while i < len && (d as usize) & (WORD_ALIGN - 1) != 0 {
            // SAFETY: `i < len`, so both `s` and `d` stay within their verified bounds.
            unsafe {
                d.write_volatile(s.read());
                s = s.add(1);
                d = d.add(1);
            }
            i += 1;
        }
        while len - i >= 8 {
            // SAFETY: `d` is `u64`-aligned with >= 8 bytes in verified SHM bounds; `s` has >= 8 bytes.
            unsafe {
                let word = s.cast::<u64>().read_unaligned();
                d.cast::<u64>().write_volatile(word);
                s = s.add(8);
                d = d.add(8);
            }
            i += 8;
        }
        while i < len {
            // SAFETY: `i < len`, so both `s` and `d` stay within their verified bounds.
            unsafe {
                d.write_volatile(s.read());
                s = s.add(1);
                d = d.add(1);
            }
            i += 1;
        }
        true
    }

    pub(super) fn write_dirty(
        &mut self,
        src: &[u8],
        width: u32,
        height: u32,
        stride: u32,
        full: bool,
        dirty_rects: &[[u32; 4]],
    ) -> bool {
        let Some(src_row_bytes) = (width as usize).checked_mul(4) else { return false };
        let Some(src_total) = src_row_bytes.checked_mul(height as usize) else { return false };
        let dst_stride = stride as usize;
        if src.len() != src_total || dst_stride < src_row_bytes {
            return false;
        }
        let Some(dst_total) = dst_stride.checked_mul(height as usize) else { return false };
        if dst_total > self.len {
            return false;
        }
        if full {
            if dst_stride == src_row_bytes {
                if !self.write_span(0, src) {
                    return false;
                }
            } else {
                for y in 0..(height as usize) {
                    let s_off = y * src_row_bytes;
                    let d_off = y * dst_stride;
                    if !self.write_span(d_off, &src[s_off..s_off + src_row_bytes]) {
                        return false;
                    }
                }
            }
            std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
            return true;
        }
        for &[rx, ry, rw, rh] in dirty_rects {
            let Some(x1) = rx.checked_add(rw) else { return false };
            let Some(y1) = ry.checked_add(rh) else { return false };
            if rw == 0 || rh == 0 || x1 > width || y1 > height {
                return false;
            }
            let Some(x_bytes) = (rx as usize).checked_mul(4) else { return false };
            let Some(row_bytes) = (rw as usize).checked_mul(4) else { return false };
            if rx == 0 && rw == width && dst_stride == src_row_bytes {
                let Some(start) = (ry as usize).checked_mul(src_row_bytes) else { return false };
                let Some(len) = (rh as usize).checked_mul(src_row_bytes) else { return false };
                let Some(end) = start.checked_add(len) else { return false };
                if end > src_total || end > dst_total || !self.write_span(start, &src[start..end]) {
                    return false;
                }
                continue;
            }
            for row in 0..(rh as usize) {
                let y = ry as usize + row;
                let Some(s_off) = y.checked_mul(src_row_bytes).and_then(|o| o.checked_add(x_bytes)) else { return false };
                let Some(d_off) = y.checked_mul(dst_stride).and_then(|o| o.checked_add(x_bytes)) else { return false };
                let Some(s_end) = s_off.checked_add(row_bytes) else { return false };
                let Some(d_end) = d_off.checked_add(row_bytes) else { return false };
                if s_end > src_total || d_end > dst_total || !self.write_span(d_off, &src[s_off..s_end]) {
                    return false;
                }
            }
        }
        std::sync::atomic::fence(std::sync::atomic::Ordering::Release);
        true
    }
}

impl Drop for EngineShmSlot {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        #[cfg(unix)]
        // SAFETY: `self.ptr` and `self.len` came from `libc::mmap` in `map_fd`.
        unsafe {
            let _ = libc::munmap(self.ptr.cast::<libc::c_void>(), self.len);
        }
        #[cfg(windows)]
        // SAFETY: `self.ptr` came from `MapViewOfFile` in `map_handle`.
        unsafe {
            use windows::Win32::System::Memory::{MEMORY_MAPPED_VIEW_ADDRESS, UnmapViewOfFile};
            let _ = UnmapViewOfFile(MEMORY_MAPPED_VIEW_ADDRESS { Value: self.ptr.cast() });
        }
    }
}
