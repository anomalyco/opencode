use std::io::{self, BufRead};
use std::time::Duration;

use rune::time::Instant;

use super::UnixStream;

const MAX_WIRE_LINE_BYTES: usize = 32 * 1024 * 1024;
/// Line size considered large for deferred receive-buffer reclamation (matches `fd_lines.rs`).
const LARGE_LINE_BYTES: usize = 64 * 1024;
/// Capacity above which the RX buffer is reclaimed after `SHRINK_IDLE` without a large line.
const SHRINK_CAP_THRESHOLD: usize = 256 * 1024;
/// Target capacity retained once an oversized RX buffer is reclaimed.
const RETAIN_CAP_BYTES: usize = 64 * 1024;
/// Immediate-shrink threshold when `set_read_timeout` fails or is unsupported.
const FALLBACK_SHRINK_CAP: usize = 1024 * 1024;
/// Idle window before shrinking an oversized receive buffer (matches `fd_lines.rs`).
const SHRINK_IDLE: Duration = Duration::from_secs(5);
/// Floor on armed `SO_RCVTIMEO` so tiny remainders never pass zero or spin mid-line.
const MIN_READ_TIMEOUT: Duration = Duration::from_millis(50);
/// Minimum drop in remaining idle time before shortening an already-armed socket timeout.
const TIMEOUT_REARM_STEP: Duration = Duration::from_millis(250);

pub(super) enum BoundedLine {
    Line,
    Oversized,
    Timeout,
    Eof,
}

/// Explicit idle-reclamation state for the non-Linux RX scratch buffer.
#[derive(Clone, Copy, Default)]
pub(super) enum RxBufShrink {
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
    pub(super) fn prepare(&mut self, raw: &mut Vec<u8>, stream: &UnixStream) {
        let was_large = raw.len() > LARGE_LINE_BYTES;
        raw.clear();
        let capacity = raw.capacity();
        if capacity <= SHRINK_CAP_THRESHOLD {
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
            ShrinkEffect::Shrink => raw.shrink_to(RETAIN_CAP_BYTES),
            ShrinkEffect::ShrinkAndDisarm => {
                raw.shrink_to(RETAIN_CAP_BYTES);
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
                    raw.shrink_to(RETAIN_CAP_BYTES);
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
        if let Some(pos) = avail.iter().position(|&b| b == b'\n') {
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
    if oversized || std::str::from_utf8(raw).is_err() {
        return BoundedLine::Oversized;
    }
    BoundedLine::Line
}
