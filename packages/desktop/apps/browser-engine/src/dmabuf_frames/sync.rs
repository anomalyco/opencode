//! Kernel implicit-sync fence waits for imported Linux dmabufs.

use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};
use std::time::{Duration, Instant};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AcquireNote {
    ExportSync { eintr: u32, waited_ms: u32 },
    DirectPoll { eintr: u32, waited_ms: u32 },
}

#[allow(unsafe_code)]
fn poll_readable(fd: i32, deadline: Instant) -> Result<u32, String> {
    let mut eintr = 0u32;
    loop {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err("timed out waiting for Chromium's dmabuf write fence".into());
        }
        let timeout_ms = remaining.as_millis().clamp(1, i32::MAX as u128) as i32;
        let mut pfd = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
        // SAFETY: one pollfd over a live descriptor for this call.
        let rc = unsafe { libc::poll(&mut pfd, 1, timeout_ms) };
        if rc > 0 {
            if (pfd.revents & (libc::POLLERR | libc::POLLNVAL)) != 0 || (pfd.revents & libc::POLLIN) == 0 {
                return Err(format!("dmabuf fence poll failed (revents={:#x})", pfd.revents));
            }
            return Ok(eintr);
        }
        if rc == 0 {
            return Err("timed out waiting for Chromium's dmabuf write fence".into());
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            eintr = eintr.saturating_add(1);
            continue;
        }
        return Err(format!("dmabuf fence poll error: {err}"));
    }
}

/// Waits (up to a second) for the GPU work still writing dmabuf `fd`, as far as the kernel
/// tracks it: its implicit write fences, exported as a sync file (`DMA_BUF_IOCTL_EXPORT_SYNC_FILE`,
/// Linux 6.0+), falling back to direct `poll(POLLIN)` on older kernels (`ENOTTY`/`ENOSYS`).
#[allow(unsafe_code)]
pub(super) fn acquire(fd: i32) -> Result<AcquireNote, String> {
    #[repr(C)]
    struct ExportSyncFile {
        flags: u32,
        fd: i32,
    }
    const DMA_BUF_IOCTL_EXPORT_SYNC_FILE: libc::c_ulong = 0xC008_6202;
    const DMA_BUF_SYNC_READ: u32 = 1;
    let started = Instant::now();
    let deadline = started + Duration::from_secs(1);
    let mut ioctl_eintr = 0u32;
    let sync_fd = loop {
        let mut arg = ExportSyncFile { flags: DMA_BUF_SYNC_READ, fd: -1 };
        // SAFETY: the ioctl fills `arg` with a new sync file descriptor this then owns.
        if unsafe { libc::ioctl(fd, DMA_BUF_IOCTL_EXPORT_SYNC_FILE as _, &mut arg) } == 0 {
            break arg.fd;
        }
        let err = std::io::Error::last_os_error();
        if err.raw_os_error() == Some(libc::EINTR) {
            ioctl_eintr = ioctl_eintr.saturating_add(1);
            if Instant::now() >= deadline {
                return Err("timed out exporting Chromium's dmabuf sync file".into());
            }
            continue;
        }
        if matches!(err.raw_os_error(), Some(libc::ENOTTY | libc::ENOSYS | libc::EOPNOTSUPP)) {
            let poll_eintr = poll_readable(fd, deadline)?;
            let waited_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
            return Ok(AcquireNote::DirectPoll { eintr: ioctl_eintr.saturating_add(poll_eintr), waited_ms });
        }
        return Err(format!("dmabuf sync file export failed: {err}"));
    };
    if sync_fd < 0 {
        return Err("dmabuf sync file export returned an invalid fd".into());
    }
    // SAFETY: `DMA_BUF_IOCTL_EXPORT_SYNC_FILE` created a new fd this now owns.
    let sync = unsafe { OwnedFd::from_raw_fd(sync_fd) };
    let poll_eintr = poll_readable(sync.as_raw_fd(), deadline)?;
    let waited_ms = started.elapsed().as_millis().min(u32::MAX as u128) as u32;
    Ok(AcquireNote::ExportSync { eintr: ioctl_eintr.saturating_add(poll_eintr), waited_ms })
}
