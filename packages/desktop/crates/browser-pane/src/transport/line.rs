#[cfg(not(target_os = "linux"))]
use std::io::{self, BufRead};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::Duration;

use rune::time::Instant;

use super::UnixStream;

#[cfg(not(target_os = "linux"))]
const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
/// Read chunk / `BufReader` capacity for the engine wire stream (matches `fd_lines.rs`).
pub(crate) const RX_READ_BUF_BYTES: usize = 256 * 1024;
/// Line size considered large for deferred receive-buffer reclamation (shared with `fd_lines.rs`).
pub(crate) const LARGE_LINE_BYTES: usize = 64 * 1024;
/// Capacity above which the non-Linux RX buffer is reclaimed after `SHRINK_IDLE` without a large line.
#[cfg(not(target_os = "linux"))]
const SHRINK_CAP_THRESHOLD: usize = 256 * 1024;
/// Target capacity retained once an oversized non-Linux RX buffer is reclaimed.
#[cfg(not(target_os = "linux"))]
const RETAIN_CAP_BYTES: usize = 64 * 1024;
/// Immediate-shrink threshold when `set_read_timeout` fails, is unsupported, or a line is oversized.
pub(crate) const FALLBACK_SHRINK_CAP: usize = 1024 * 1024;
/// Idle window before shrinking an oversized receive buffer (shared with `fd_lines.rs`).
const SHRINK_IDLE: Duration = Duration::from_secs(5);
/// Floor on armed `SO_RCVTIMEO` so tiny remainders never pass zero or spin mid-line.
const MIN_READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Minimum drop in remaining idle time before shortening an already-armed socket timeout.
const TIMEOUT_REARM_STEP: Duration = Duration::from_millis(250);

static RX_BUF_BYTES: AtomicUsize = AtomicUsize::new(0);

/// Total variable-size RX line scratch buffer capacity across active engine connections.
pub(crate) fn rx_buf_bytes() -> usize {
    RX_BUF_BYTES.load(Ordering::Relaxed)
}

/// Tracks one RX reader's current buffer capacity in `RX_BUF_BYTES`, subtracting on drop.
#[derive(Default)]
pub(crate) struct RxBufGauge {
    recorded: usize,
}

impl RxBufGauge {
    #[inline]
    pub(crate) fn record(&mut self, bytes: usize) {
        if bytes == self.recorded {
            return;
        }
        if bytes > self.recorded {
            RX_BUF_BYTES.fetch_add(bytes - self.recorded, Ordering::Relaxed);
        } else {
            RX_BUF_BYTES.fetch_sub(self.recorded - bytes, Ordering::Relaxed);
        }
        self.recorded = bytes;
    }
}

impl Drop for RxBufGauge {
    fn drop(&mut self) {
        if self.recorded > 0 {
            RX_BUF_BYTES.fetch_sub(self.recorded, Ordering::Relaxed);
        }
    }
}

#[cfg(not(target_os = "linux"))]
pub(super) enum BoundedLine {
    Line,
    Oversized,
    Timeout,
    Eof,
}

/// Explicit idle-reclamation state for the engine RX scratch buffer (shared with `fd_lines.rs`).
#[derive(Clone, Copy, Default)]
pub(crate) enum RxBufShrink {
    /// Buffer is compact (`<= SHRINK_CAP_THRESHOLD`) and no socket read timeout is armed.
    #[default]
    Idle,
    /// Buffer exceeds `SHRINK_CAP_THRESHOLD`; `SO_RCVTIMEO` is armed to `timeout` so an idle
    /// reader wakes to shrink it instead of blocking indefinitely with a multi-MiB buffer.
    Armed {
        last_large_at: Instant,
        timeout: Duration,
    },
    /// `set_read_timeout` returned an error; buffers above `FALLBACK_SHRINK_CAP` shrink
    /// immediately after each line, and smaller ones shrink once `SHRINK_IDLE` passes.
    NoTimeout { last_large_at: Option<Instant> },
}

#[derive(Clone, Copy)]
enum ShrinkEffect {
    None,
    Arm {
        last_large_at: Instant,
        timeout: Duration,
    },
    Shrink,
    ShrinkAndDisarm,
}

impl RxBufShrink {
    /// Clears `raw` after the previous line was handled, reclaiming excess capacity once
    /// `SHRINK_IDLE` has elapsed since the last large line and arming or disarming the stream's
    /// read timeout only when needed.
    #[cfg(not(target_os = "linux"))]
    pub(super) fn prepare(&mut self, raw: &mut Vec<u8>, stream: &UnixStream) {
        let was_large = raw.len() > LARGE_LINE_BYTES;
        raw.clear();
        self.prepare_empty(
            raw,
            was_large,
            SHRINK_CAP_THRESHOLD,
            RETAIN_CAP_BYTES,
            stream,
        );
    }

    /// Reclaims excess capacity from an already-empty `raw` buffer once `SHRINK_IDLE` has elapsed
    /// since the last large line, arming or disarming `stream`'s read timeout only when needed.
    pub(crate) fn prepare_empty(
        &mut self,
        raw: &mut Vec<u8>,
        was_large: bool,
        threshold: usize,
        retain: usize,
        stream: &UnixStream,
    ) {
        let capacity = raw.capacity();
        if capacity <= threshold {
            match *self {
                Self::Idle
                | Self::NoTimeout {
                    last_large_at: None,
                } => {}
                Self::Armed { .. } => {
                    *self = if stream.set_read_timeout(None).is_ok() {
                        Self::Idle
                    } else {
                        Self::NoTimeout {
                            last_large_at: None,
                        }
                    };
                }
                Self::NoTimeout {
                    last_large_at: Some(_),
                } => {
                    *self = Self::NoTimeout {
                        last_large_at: None,
                    };
                }
            }
            return;
        }
        match self.step_large(was_large, capacity, Instant::now()) {
            ShrinkEffect::None => {}
            ShrinkEffect::Shrink => raw.shrink_to(retain),
            ShrinkEffect::ShrinkAndDisarm => {
                raw.shrink_to(retain);
                *self = if stream.set_read_timeout(None).is_ok() {
                    Self::Idle
                } else {
                    Self::NoTimeout {
                        last_large_at: None,
                    }
                };
            }
            ShrinkEffect::Arm {
                last_large_at,
                timeout,
            } => {
                if stream.set_read_timeout(Some(timeout)).is_ok() {
                    *self = Self::Armed {
                        last_large_at,
                        timeout,
                    };
                } else if capacity > FALLBACK_SHRINK_CAP {
                    raw.shrink_to(retain);
                    *self = Self::NoTimeout {
                        last_large_at: None,
                    };
                } else {
                    *self = Self::NoTimeout {
                        last_large_at: Some(last_large_at),
                    };
                }
            }
        }
    }

    fn step_large(&mut self, was_large: bool, capacity: usize, now: Instant) -> ShrinkEffect {
        match *self {
            Self::Idle if !was_large => ShrinkEffect::Shrink,
            Self::Idle => ShrinkEffect::Arm {
                last_large_at: now,
                timeout: SHRINK_IDLE,
            },
            Self::Armed {
                last_large_at,
                timeout,
            } => {
                let last_large_at = if was_large { now } else { last_large_at };
                let elapsed = now.saturating_duration_since(last_large_at);
                if elapsed >= SHRINK_IDLE {
                    return ShrinkEffect::ShrinkAndDisarm;
                }
                let want = SHRINK_IDLE.saturating_sub(elapsed).max(MIN_READ_TIMEOUT);
                if want > timeout || timeout.saturating_sub(want) >= TIMEOUT_REARM_STEP {
                    ShrinkEffect::Arm {
                        last_large_at,
                        timeout: want,
                    }
                } else {
                    *self = Self::Armed {
                        last_large_at,
                        timeout,
                    };
                    ShrinkEffect::None
                }
            }
            Self::NoTimeout { last_large_at } => {
                if capacity > FALLBACK_SHRINK_CAP {
                    *self = Self::NoTimeout {
                        last_large_at: None,
                    };
                    return ShrinkEffect::Shrink;
                }
                let Some(last_large_at) = was_large.then_some(now).or(last_large_at) else {
                    return ShrinkEffect::Shrink;
                };
                if now.saturating_duration_since(last_large_at) >= SHRINK_IDLE {
                    *self = Self::NoTimeout {
                        last_large_at: None,
                    };
                    ShrinkEffect::Shrink
                } else {
                    *self = Self::NoTimeout {
                        last_large_at: Some(last_large_at),
                    };
                    ShrinkEffect::None
                }
            }
        }
    }
}

#[cfg(not(target_os = "linux"))]
#[inline]
fn find_newline(bytes: &[u8]) -> Option<usize> {
    #[cfg(unix)]
    {
        memchr::memchr(b'\n', bytes)
    }
    #[cfg(not(unix))]
    {
        bytes.iter().position(|&b| b == b'\n')
    }
}

/// Reads the next bounded (`<= MAX_WIRE_LINE_BYTES`) newline-delimited wire line into `raw`.
/// Skips a separate full-line UTF-8 scan (matching Linux `FdLines`): `parse_cpu_frame_bytes` +
/// `base64::decode_slice` validate ASCII/base64 and `serde_json::from_slice` validates UTF-8.
#[cfg(not(target_os = "linux"))]
pub(super) fn read_bounded_wire_line<R: BufRead>(reader: &mut R, raw: &mut Vec<u8>) -> BoundedLine {
    raw.clear();
    let mut oversized = false;
    loop {
        let avail = match reader.fill_buf() {
            Ok(avail) => avail,
            Err(err) => match err.kind() {
                io::ErrorKind::Interrupted => continue,
                io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => {
                    if raw.is_empty() && !oversized {
                        return BoundedLine::Timeout;
                    }
                    continue;
                }
                _ => return BoundedLine::Eof,
            },
        };
        if avail.is_empty() {
            if raw.is_empty() && !oversized {
                return BoundedLine::Eof;
            }
            break;
        }
        if let Some(pos) = find_newline(avail) {
            if !oversized && raw.len() + pos <= MAX_WIRE_LINE_BYTES {
                raw.extend_from_slice(&avail[..pos]);
            } else {
                oversized = true;
            }
            reader.consume(pos + 1);
            break;
        }
        let n = avail.len();
        if !oversized && raw.len() + n <= MAX_WIRE_LINE_BYTES {
            raw.extend_from_slice(avail);
        } else {
            oversized = true;
            raw.clear();
        }
        reader.consume(n);
    }
    if oversized {
        raw.clear();
        if raw.capacity() > FALLBACK_SHRINK_CAP {
            raw.shrink_to(RETAIN_CAP_BYTES);
        }
        return BoundedLine::Oversized;
    }
    BoundedLine::Line
}
