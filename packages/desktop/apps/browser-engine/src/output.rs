//! Reliable control messages and one replaceable software paint per tab. A paint notification
//! occupies its place in the same FIFO as control messages; replacement never adds queue entries.
use std::collections::HashMap;
use std::sync::{Arc, Mutex, mpsc};

use base64::Engine as _;
use crate::wire::EngineMsg;

/// A file descriptor sent with a message (`SCM_RIGHTS`); none off Unix.
#[cfg(unix)]
pub type Fd = std::os::fd::OwnedFd;
#[cfg(not(unix))]
pub type Fd = std::convert::Infallible;

/// Legacy base64-over-NDJSON `CpuFrame` pixel cap (~23 MiB raw BGRA -> ~30.7 MiB base64) so
/// 4K HiDPI software frames stay strictly below the host's 32 MiB wire line cap instead of being
/// dropped as oversized. C5.2 replaces base64 `CpuFrame` transport with shared-memory (SHM) rings
/// so full-resolution >32 MiB 4K payloads cross zero-copy without base64 or downscaling.
const MAX_BASE64_CPU_PIXELS: usize = (23 * 1024 * 1024) / 4;

pub struct Paint {
    pub frame_id: u64,
    pub width: u32,
    pub height: u32,
    pub bgra: Vec<u8>,
}

/// Downscales an oversized BGRA software frame via integer box sampling when its base64 wire
/// line would exceed the 32 MiB NDJSON cap (removed once C5.2 switches CPU frames to SHM).
/// Returns the wire-ready paint plus `true` when the dimensions were reduced.
fn fit_paint_for_base64_wire(paint: Paint) -> (Paint, bool) {
    let expected = (paint.width as usize).saturating_mul(paint.height as usize).saturating_mul(4);
    if paint.width == 0 || paint.height == 0 || paint.bgra.len() != expected {
        return (paint, false);
    }
    let pixels = (paint.width as usize).saturating_mul(paint.height as usize);
    if pixels <= MAX_BASE64_CPU_PIXELS {
        return (paint, false);
    }
    let scale = (MAX_BASE64_CPU_PIXELS as f64 / pixels as f64).sqrt();
    let mut dst_w = ((f64::from(paint.width) * scale).floor() as u32).clamp(1, paint.width);
    let mut dst_h = ((f64::from(paint.height) * scale).floor() as u32).clamp(1, paint.height);
    while (dst_w as usize).saturating_mul(dst_h as usize) > MAX_BASE64_CPU_PIXELS {
        if dst_w >= dst_h && dst_w > 1 {
            dst_w -= 1;
        } else if dst_h > 1 {
            dst_h -= 1;
        } else {
            break;
        }
    }
    let (sw, sh, dw, dh) = (paint.width as usize, paint.height as usize, dst_w as usize, dst_h as usize);
    let mut out = vec![0u8; dw.saturating_mul(dh).saturating_mul(4)];
    let x_ranges: Vec<(usize, usize)> = (0..dw)
        .map(|dx| {
            let x0 = ((dx as u64) * u64::from(paint.width) / u64::from(dst_w)) as usize;
            let x1 = (((dx as u64 + 1) * u64::from(paint.width)).div_ceil(u64::from(dst_w)) as usize)
                .clamp(x0 + 1, sw);
            (x0, x1)
        })
        .collect();
    for dy in 0..dh {
        let y0 = ((dy as u64) * u64::from(paint.height) / u64::from(dst_h)) as usize;
        let y1 = (((dy as u64 + 1) * u64::from(paint.height)).div_ceil(u64::from(dst_h)) as usize)
            .clamp(y0 + 1, sh);
        let dst_row = &mut out[dy * dw * 4..(dy + 1) * dw * 4];
        for (dx, &(x0, x1)) in x_ranges.iter().enumerate() {
            let (mut b, mut g, mut r, mut a, mut n) = (0u64, 0u64, 0u64, 0u64, 0u64);
            for sy in y0..y1 {
                let row_off = sy * sw * 4;
                for sx in x0..x1 {
                    let off = row_off + sx * 4;
                    b += u64::from(paint.bgra[off]);
                    g += u64::from(paint.bgra[off + 1]);
                    r += u64::from(paint.bgra[off + 2]);
                    a += u64::from(paint.bgra[off + 3]);
                    n += 1;
                }
            }
            let half = n / 2;
            let dst_off = dx * 4;
            dst_row[dst_off] = ((b + half) / n) as u8;
            dst_row[dst_off + 1] = ((g + half) / n) as u8;
            dst_row[dst_off + 2] = ((r + half) / n) as u8;
            dst_row[dst_off + 3] = ((a + half) / n) as u8;
        }
    }
    let downscaled = dst_w < paint.width || dst_h < paint.height;
    (Paint { frame_id: paint.frame_id, width: dst_w, height: dst_h, bgra: out }, downscaled)
}

enum Entry {
    Message(Box<EngineMsg>, Vec<Fd>),
    Paint(u64),
}

#[derive(Clone)]
pub struct Output {
    entries: mpsc::Sender<Entry>,
    pending: Arc<Mutex<HashMap<u64, Paint>>>,
}

impl Output {
    pub fn channel() -> (Self, impl Iterator<Item = (EngineMsg, Vec<Fd>)>) {
        let (entries, rx) = mpsc::channel();
        let pending = Arc::new(Mutex::new(HashMap::<u64, Paint>::new()));
        let output = Self { entries, pending: pending.clone() };
        let messages = rx.into_iter().filter_map(move |entry| match entry {
            Entry::Message(msg, fds) => Some((*msg, fds)),
            Entry::Paint(tab_id) => {
                let (paint, downscaled) = fit_paint_for_base64_wire(pending.lock().unwrap().remove(&tab_id)?);
                Some((
                    EngineMsg::CpuFrame {
                        tab_id,
                        frame_id: paint.frame_id,
                        width: paint.width,
                        height: paint.height,
                        bgra_b64: base64::engine::general_purpose::STANDARD.encode(paint.bgra),
                        downscaled,
                    },
                    Vec::new(),
                ))
            }
        });
        (output, messages)
    }

    /// A sink `Output` whose receiver is dropped: used by internal helper browsers (such as the
    /// extension tab-ID seed probe) so they never emit wire messages to the desktop app.
    pub fn null() -> Self {
        let (entries, _rx) = mpsc::channel();
        Self { entries, pending: Arc::new(Mutex::new(HashMap::new())) }
    }

    pub fn send(&self, msg: EngineMsg) -> Result<(), ()> {
        self.send_with(msg, Vec::new())
    }

    /// `msg` with file descriptors the app receives alongside it.
    pub fn send_with(&self, msg: EngineMsg, fds: Vec<Fd>) -> Result<(), ()> {
        if let EngineMsg::TabClosed { tab_id } = &msg {
            self.pending.lock().unwrap().remove(tab_id);
        }
        self.entries.send(Entry::Message(Box::new(msg), fds)).map_err(|_| ())
    }

    pub fn paint(&self, tab_id: u64, paint: Paint) -> Result<(), ()> {
        let mut pending = self.pending.lock().unwrap();
        if pending.insert(tab_id, paint).is_none() && self.entries.send(Entry::Paint(tab_id)).is_err() {
            pending.remove(&tab_id);
            return Err(());
        }
        Ok(())
    }
}

/// Writes `line` to `stream`, with `fds` attached to its first byte, so the reader gets them no
/// later than the line.
#[cfg(unix)]
#[allow(unsafe_code)]
pub fn write_with_fds(stream: &std::os::unix::net::UnixStream, line: &[u8], fds: &[Fd]) -> std::io::Result<()> {
    use std::io::Write as _;
    use std::os::fd::AsRawFd;
    if fds.is_empty() {
        return (&*stream).write_all(line);
    }
    let raw: Vec<i32> = fds.iter().map(AsRawFd::as_raw_fd).collect();
    let bytes = std::mem::size_of_val(raw.as_slice());
    // SAFETY: CMSG_SPACE/CMSG_LEN are pure size computations. The buffer is u64s, so its headers
    // are aligned as `cmsghdr` needs.
    let space = unsafe { libc::CMSG_SPACE(bytes as u32) } as usize;
    let mut control = vec![0u64; space.div_ceil(8)];
    let mut iov = libc::iovec { iov_base: line.as_ptr() as *mut _, iov_len: line.len() };
    // SAFETY: an all-zero msghdr is valid; its pointers are set below to buffers that outlive the call.
    let mut msg: libc::msghdr = unsafe { std::mem::zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1;
    msg.msg_control = control.as_mut_ptr().cast();
    msg.msg_controllen = space as _;
    // SAFETY: the control buffer is CMSG_SPACE(bytes) long, so its first header and data fit.
    let sent = unsafe {
        let header = libc::CMSG_FIRSTHDR(&msg);
        (*header).cmsg_level = libc::SOL_SOCKET;
        (*header).cmsg_type = libc::SCM_RIGHTS;
        (*header).cmsg_len = libc::CMSG_LEN(bytes as u32) as _;
        std::ptr::copy_nonoverlapping(raw.as_ptr().cast::<u8>(), libc::CMSG_DATA(header), bytes);
        libc::sendmsg(stream.as_raw_fd(), &msg, libc::MSG_NOSIGNAL)
    };
    if sent < 0 {
        return Err(std::io::Error::last_os_error());
    }
    (&*stream).write_all(&line[sent as usize..])
}
