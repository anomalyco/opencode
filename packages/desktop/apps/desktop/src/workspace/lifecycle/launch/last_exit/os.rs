//! OS-specific fatal exception hooks and allocation-free raw file I/O for `last_exit`.
#![allow(unsafe_code)]

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod win;

#[cfg(unix)]
pub(super) use unix::*;
#[cfg(windows)]
pub(super) use win::*;

pub(super) struct LeaseGuard(isize);

impl Drop for LeaseGuard {
    fn drop(&mut self) {
        close_raw(self.0);
    }
}

pub(super) enum LeaseProbe {
    /// Acquired an exclusive non-blocking lock on `opencode.sqlite-boot` until dropped.
    Held(LeaseGuard),
    /// Could not probe or lock (missing directory, read-only volume, or locking unsupported).
    Unchecked,
    /// Another process currently holds the profile lease.
    Busy,
}
