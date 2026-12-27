//! Linux: the engine's lines, with the file descriptors it sends beside some of them
//! (`SCM_RIGHTS`, only with `EngineMsg::DmabufPool` lines). The engine sends a line with
//! descriptors in one `sendmsg`, attached to its first byte, and a read never takes two sends'
//! descriptors (the kernel stops after one), so a read's descriptors belong to the one pool line
//! that starts within it. They're kept with the stream range the read covered, handed to that
//! line (`take_fds`), and closed once reading has passed the range unclaimed.
#![allow(unsafe_code)]

use std::collections::VecDeque;
use std::io;
use std::os::fd::{AsRawFd, FromRawFd, OwnedFd};

use crate::transport::{
    FALLBACK_SHRINK_CAP, LARGE_LINE_BYTES, RX_READ_BUF_BYTES, RxBufGauge, RxBufShrink, UnixStream,
};

/// How much one read asks for: a BGRA paint's line is megabytes long.
const READ: usize = RX_READ_BUF_BYTES;
/// Hard cap on one NDJSON wire line from the engine (matches `transport/line.rs`).
const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
/// Descriptors one read takes at most (a pool sends three).
const MAX_FDS: usize = 16;
/// Hard cap on total accumulated unread descriptors awaiting a line across queued reads.
const MAX_PENDING_FDS: usize = 32;
/// Inline `cmsg` storage covering `MAX_FDS` (`CMSG_SPACE(64)` is 80 B on 64-bit Linux).
const STACK_CTRL_WORDS: usize = 16;

pub(crate) struct FdLines {
    stream: UnixStream,
    buf: Vec<u8>,
    /// Where the next line starts in `buf`, and how far it has been searched for its end.
    start: usize,
    scanned: usize,
    /// The stream offset of `buf[0]`.
    base: u64,
    /// Each read's descriptors, with the stream range it covered.
    fds: VecDeque<(std::ops::Range<u64>, Vec<OwnedFd>)>,
    /// Shared `SO_RCVTIMEO` idle-reclamation state machine (uses `rune::time::Instant`).
    shrink: RxBufShrink,
    /// Whether a delivered line since the buffer was last emptied exceeded `LARGE_LINE_BYTES`.
    had_large_line: bool,
    /// Tracks `buf.capacity()` in `app.browser.rx_buf` and subtracts on drop.
    gauge: RxBufGauge,
}

impl FdLines {
    pub(crate) fn new(stream: UnixStream) -> Self {
        Self {
            stream,
            buf: Vec::new(),
            start: 0,
            scanned: 0,
            base: 0,
            fds: VecDeque::new(),
            shrink: RxBufShrink::default(),
            had_large_line: false,
            gauge: RxBufGauge::default(),
        }
    }

    /// Borrows the next bounded (`<= 32 MiB`) line (including its trailing `\n`, or empty at EOF)
    /// directly from the internal receive buffer without copying or re-validating UTF-8, along
    /// with its stream offset for [`Self::take_fds`]. Oversized lines and their descriptors are
    /// discarded safely.
    pub(crate) fn read_line_bytes(&mut self) -> io::Result<(&[u8], u64)> {
        loop {
            let mut oversized = false;
            let end = loop {
                if let Some(i) = memchr::memchr(b'\n', &self.buf[self.scanned..]) {
                    let end = self.scanned + i + 1;
                    if end - self.start > MAX_WIRE_LINE_BYTES {
                        oversized = true;
                    }
                    break end;
                }
                self.scanned = self.buf.len();
                if self.start > 0 {
                    if self.start == self.buf.len() {
                        self.buf.clear();
                    } else {
                        self.buf.drain(..self.start);
                    }
                    self.base = self.base.saturating_add(self.start as u64);
                    self.scanned -= self.start;
                    self.start = 0;
                }
                if self.buf.len() > MAX_WIRE_LINE_BYTES {
                    oversized = true;
                    let dropped = self.buf.len();
                    self.buf.clear();
                    self.shrink_if_above_fallback();
                    self.base = self.base.saturating_add(dropped as u64);
                    self.scanned = 0;
                    while self.fds.front().is_some_and(|(range, _)| range.end <= self.base) {
                        self.fds.pop_front();
                    }
                }
                if self.buf.is_empty() && !oversized {
                    self.maybe_shrink();
                }
                let n = match self.recv() {
                    Ok(n) => n,
                    Err(e)
                        if matches!(
                            e.kind(),
                            io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                        ) =>
                    {
                        if self.buf.is_empty() && !oversized {
                            return Err(e);
                        }
                        continue;
                    }
                    Err(e) => return Err(e),
                };
                if n == 0 {
                    if oversized {
                        self.base = self.base.saturating_add(self.buf.len() as u64);
                        self.buf.clear();
                        self.shrink_if_above_fallback();
                        self.start = 0;
                        self.scanned = 0;
                        self.fds.clear();
                        return Ok((&[], self.base));
                    }
                    break self.buf.len();
                }
            };
            if oversized {
                let discard_end = self.base.saturating_add(end as u64);
                while self.fds.front().is_some_and(|(range, _)| range.end <= discard_end) {
                    self.fds.pop_front();
                }
                if end == self.buf.len() {
                    self.buf.clear();
                    self.shrink_if_above_fallback();
                    self.base = discard_end;
                    self.start = 0;
                    self.scanned = 0;
                } else {
                    self.start = end;
                    self.scanned = end;
                }
                continue;
            }
            return Ok(self.take_bytes(end));
        }
    }

    /// The descriptors sent with the pool line at stream offset `at`.
    pub(crate) fn take_fds(&mut self, at: u64) -> Vec<OwnedFd> {
        match self.fds.iter().position(|(range, _)| range.contains(&at)) {
            Some(i) => self.fds.remove(i).map(|(_, fds)| fds).unwrap_or_default(),
            None => Vec::new(),
        }
    }

    fn shrink_if_above_fallback(&mut self) {
        if self.buf.capacity() > FALLBACK_SHRINK_CAP {
            self.buf.shrink_to(READ);
            self.gauge.record(self.buf.capacity());
        }
    }

    fn maybe_shrink(&mut self) {
        let was_large = std::mem::take(&mut self.had_large_line);
        self.shrink
            .prepare_empty(&mut self.buf, was_large, READ * 2, READ, &self.stream);
        self.gauge.record(self.buf.capacity());
    }

    fn take_bytes(&mut self, end: usize) -> (&[u8], u64) {
        let at = self.base + self.start as u64;
        // Reads that ended before this line are past: their unclaimed descriptors close.
        while self.fds.front().is_some_and(|(range, _)| range.end <= at) {
            self.fds.pop_front();
        }
        let start = self.start;
        if end - start > LARGE_LINE_BYTES {
            self.had_large_line = true;
        }
        self.start = end;
        self.scanned = end;
        (&self.buf[start..end], at)
    }

    fn recv(&mut self) -> io::Result<usize> {
        self.buf.reserve(READ);
        self.gauge.record(self.buf.capacity());
        let len = self.buf.len();
        let at = self.base + len as u64;
        let spare = self.buf.capacity() - len;
        // SAFETY: `len` is within the allocation; the spare capacity starts there.
        let mut iov = libc::iovec { iov_base: unsafe { self.buf.as_mut_ptr().add(len) }.cast(), iov_len: spare };
        // SAFETY: CMSG_SPACE is a pure size computation. `u64` alignment satisfies `cmsghdr`.
        let space = unsafe { libc::CMSG_SPACE((MAX_FDS * size_of::<i32>()) as u32) } as usize;
        let mut stack_ctrl = [0u64; STACK_CTRL_WORDS];
        let mut heap_ctrl = Vec::new();
        let ctrl_ptr = if space <= size_of_val(&stack_ctrl) {
            stack_ctrl.as_mut_ptr().cast()
        } else {
            heap_ctrl.resize(space.div_ceil(8), 0u64);
            heap_ctrl.as_mut_ptr().cast()
        };
        // SAFETY: an all-zero msghdr is valid; its pointers are set to buffers that outlive the call.
        let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
        msg.msg_iov = &raw mut iov;
        msg.msg_iovlen = 1;
        let n = loop {
            msg.msg_control = ctrl_ptr;
            msg.msg_controllen = space as _;
            msg.msg_flags = 0;
            // SAFETY: the iovec points at the buffer's spare capacity, the control at `ctrl_ptr`.
            let n = unsafe { libc::recvmsg(self.stream.as_raw_fd(), &raw mut msg, libc::MSG_CMSG_CLOEXEC) };
            if n >= 0 {
                break (n as usize).min(spare);
            }
            let e = io::Error::last_os_error();
            if e.kind() != io::ErrorKind::Interrupted {
                return Err(e);
            }
        };
        // SAFETY: recvmsg wrote `n <= spare` bytes into `self.buf[len..len + n]`.
        unsafe { self.buf.set_len(len + n) };
        // Descriptors cut off for want of room are lost: the line they came with gets too few,
        // which its reader treats as a broken set (`dmabuf.rs`). Stage every received descriptor
        // immediately as `OwnedFd` on the stack before any fallible heap allocation runs so zero
        // DMA-BUF descriptors can leak on unwind or excess payload.
        let mut staged: [Option<OwnedFd>; MAX_FDS] = [const { None }; MAX_FDS];
        let mut staged_len = 0usize;
        // SAFETY: walks the control headers recvmsg filled; each valid (`>= 0`) SCM_RIGHTS
        // descriptor is wrapped immediately in `OwnedFd` before any fallible step.
        unsafe {
            let mut header = libc::CMSG_FIRSTHDR(&raw const msg);
            while !header.is_null() {
                if (*header).cmsg_level == libc::SOL_SOCKET && (*header).cmsg_type == libc::SCM_RIGHTS {
                    let data = libc::CMSG_DATA(header).cast::<i32>();
                    let count = ((*header).cmsg_len as usize).saturating_sub(libc::CMSG_LEN(0) as usize) / size_of::<i32>();
                    for i in 0..count {
                        let raw_fd = data.add(i).read_unaligned();
                        if raw_fd >= 0 {
                            let owned = OwnedFd::from_raw_fd(raw_fd);
                            if staged_len < MAX_FDS {
                                staged[staged_len] = Some(owned);
                                staged_len += 1;
                            }
                        }
                    }
                }
                header = libc::CMSG_NXTHDR(&raw const msg, header);
            }
        }
        let pending: usize = self.fds.iter().map(|(_, fds)| fds.len()).sum();
        if staged_len > 0
            && (msg.msg_flags & libc::MSG_CTRUNC) == 0
            && pending.saturating_add(staged_len) <= MAX_PENDING_FDS
        {
            self.fds.reserve(1);
            let mut fds = Vec::with_capacity(staged_len);
            for slot in &mut staged[..staged_len] {
                if let Some(fd) = slot.take() {
                    fds.push(fd);
                }
            }
            self.fds.push_back((at..at.saturating_add(n as u64), fds));
        }
        if msg.msg_flags & libc::MSG_CTRUNC != 0 {
            std::io::Write::write_fmt(&mut std::io::stderr(), format_args!("browser: the engine sent more descriptors than one read takes; some were lost\n")).ok();
        }
        Ok(n)
    }
}
