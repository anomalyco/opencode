//! The engine archive as one stream of bytes, read once: first whatever an earlier try left in
//! the partial file, then the rest from the source (an HTTP `Range` from where it ended), each
//! new byte written to the partial file as it passes, so a cut-short download resumes. The
//! reader hashes everything it hands on, so the SHA-256 covers the whole archive however many
//! tries it took, and the archive unpacks while it downloads.
//!
//! A connection that goes silent (no byte and no error: a network that dropped it without
//! telling, a computer back from sleep) would hold a read for ever, since the HTTP library only
//! limits a whole body's time. So the source is read on a thread of its own (`WatchedReader`) and
//! the stream waits for its bytes with a clock: after `STALL_TIMEOUT` without one the try ends as
//! `Cut::Stalled`, the partial file keeps what came, and the next try goes on from there.

use std::fs::{File, OpenOptions};
use std::io::{Read, Seek, SeekFrom, Write};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use net_trust::sidecar::{
    BODY_LIMIT, NetReason, ReadSlice, RequestError, STALL_TIMEOUT, WatchedReader,
    classify_io_error, classify_request_error, content_range_start, get_from, local_file_url_path,
    sidecar_body_agent,
};
use rune::time::Instant;
use sha2::{Digest, Sha256};

use crate::installer::{Fault, Net, err_write};

/// The same for a download nobody waited for when a page begins to wait for it: a silence this
/// long already is reason enough to connect again at once, rather than have the page watch a
/// bar that doesn't move for the rest of `STALL_TIMEOUT`.
const JOIN_STALL: Duration = Duration::from_secs(3);
/// How often a wait for the source's next bytes asks the pace again (a page may wait now).
const STALL_SLICE: Duration = Duration::from_millis(250);

/// How fast the next bytes may come, asked before each read from the source.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pace {
    /// A page waits: as fast as they come.
    Full,
    /// Nobody waits: as fast as they come, quietly.
    Quiet,
    /// At most this many bytes a second.
    Limit(u64),
    /// Stop now and keep the partial file for later.
    Stop,
}

/// Why the stream ended before the archive did.
#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Cut {
    /// `pace` said stop; the partial file keeps what came.
    Stopped,
    /// The source sent nothing for `STALL_TIMEOUT` (or `JOIN_STALL`, when a page began to wait):
    /// its connection is dropped. The partial file keeps what came.
    Stalled,
    /// The network or the disk failed. The bytes so far stay.
    Failed(Fault),
    /// The bytes don't check out (size, hash, archive, trust rule). The partial file goes, so
    /// the next try starts over.
    Rejected(Fault),
}

/// The agent every engine request goes through: the system's certificate store (so a network
/// that inspects TLS with its own root, as companies' do, still works) and the proxy the
/// environment names.
pub(crate) fn agent(timeout: Duration) -> ureq::Agent {
    sidecar_body_agent(timeout, BODY_LIMIT)
}

pub(crate) struct Body<'a> {
    partial: File,
    /// Bytes of the partial file not yet handed on.
    replay: u64,
    source: Option<Source>,
    /// The pace when the source's last bytes came (before any, at the first read): a page that
    /// waits now and didn't then joined a download that may have gone silent before it came.
    heard_at: Option<Pace>,
    hasher: Sha256,
    /// Bytes handed on so far (the replayed ones too).
    have: u64,
    /// Bytes the partial file held when it opened: progress never shows less.
    resumed_at: u64,
    total: u64,
    progress: &'a mut dyn FnMut(u64, u64),
    pace: &'a mut dyn FnMut() -> Pace,
    window: (Instant, u64, Pace),
    last_notify: u64,
    cut: Option<Cut>,
}

impl<'a> Body<'a> {
    /// Opens `url` (`total` bytes, as the index says) after what `partial` already holds.
    /// `progress` hears `(downloaded, total)` every 256 KB of new bytes.
    pub(crate) fn open(
        url: &str,
        partial: &Path,
        total: u64,
        progress: &'a mut dyn FnMut(u64, u64),
        pace: &'a mut dyn FnMut() -> Pace,
        low: &Arc<AtomicBool>,
    ) -> Result<Self, Fault> {
        if let Some(dir) = partial.parent() {
            std::fs::create_dir_all(dir).map_err(|e| err_write(&e))?;
        }
        let mut file = OpenOptions::new().read(true).write(true).create(true).truncate(false).open(partial).map_err(|e| err_write(&e))?;
        // Locked while open, so two apps sharing the engine folder never write it at once.
        file.try_lock().map_err(|_| Fault::Busy)?;
        let mut have = file.metadata().map_or(0, |m| m.len());
        if have > total {
            file.set_len(0).map_err(|e| err_write(&e))?;
            have = 0;
        }
        let source = if have == total {
            None
        } else {
            match open_source(url, have, low)? {
                Opened::From(reader) => Some(reader),
                Opened::Whole(reader) => {
                    file.set_len(0).map_err(|e| err_write(&e))?;
                    have = 0;
                    Some(reader)
                }
            }
        };
        file.seek(SeekFrom::Start(0)).map_err(|e| err_write(&e))?;
        progress(have, total);
        Ok(Self {
            partial: file,
            replay: have,
            source,
            heard_at: None,
            hasher: Sha256::new(),
            have: 0,
            resumed_at: have,
            total,
            progress,
            pace,
            window: (Instant::now(), 0, Pace::Full),
            last_notify: have,
            cut: None,
        })
    }

    /// Bytes an earlier try left in the partial file.
    pub(crate) fn resumed_at(&self) -> u64 {
        self.resumed_at
    }

    /// Why the stream stopped early, once a read failed.
    pub(crate) fn cut(&self) -> Option<&Cut> {
        self.cut.as_ref()
    }

    /// Reads whatever the consumer left (an archive's zero padding), checks the size, and
    /// returns the SHA-256 (lowercase hex).
    pub(crate) fn finish(mut self) -> Result<String, Cut> {
        let mut rest = [0u8; 64 * 1024];
        loop {
            match self.read(&mut rest) {
                Ok(0) => break,
                Ok(_) => {}
                Err(_) => return Err(self.cut.take().unwrap_or_else(|| Cut::Failed(self.interrupted()))),
            }
        }
        self.partial.flush().ok();
        if self.have != self.total {
            return Err(Cut::Rejected(Fault::Corrupt));
        }
        (self.progress)(self.have, self.total);
        Ok(format!("{:x}", self.hasher.finalize()))
    }

    /// The connection ended part-way: what the partial file keeps for the next try.
    fn interrupted(&self) -> Fault {
        Fault::Interrupted { have: self.have.max(self.resumed_at), total: self.total }
    }

    fn fail(&mut self, cut: Cut) -> std::io::Error {
        self.partial.flush().ok();
        self.cut = Some(cut);
        std::io::Error::other("engine download cut short")
    }

    fn read_source(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let limit = match (self.pace)() {
            Pace::Stop => return Err(self.fail(Cut::Stopped)),
            p => p,
        };
        if limit != self.window.2 {
            self.window = (Instant::now(), 0, limit);
        }
        if let Pace::Limit(rate) = limit {
            // Hold the window's average at `rate`: sleep until its bytes are due.
            let due = Duration::from_secs_f64(self.window.1 as f64 / rate.max(1) as f64);
            if let Some(wait) = due.checked_sub(self.window.0.elapsed()) {
                std::thread::sleep(wait);
            }
        }
        let chunk = match limit {
            Pace::Limit(rate) => buf.len().min((rate / 8).max(4096) as usize),
            _ => buf.len(),
        };
        let heard_at = *self.heard_at.get_or_insert(limit);
        let n = loop {
            let next = match self.source.as_mut() {
                None => return Ok(0),
                Some(Source::File(file)) => file.read(&mut buf[..chunk]).map_or(ReadSlice::Failed, ReadSlice::Bytes),
                Some(Source::Network(watched)) => watched.read_slice(&mut buf[..chunk], STALL_SLICE),
            };
            match next {
                ReadSlice::Bytes(n) => break n,
                ReadSlice::Failed => {
                    let cut = Cut::Failed(self.interrupted());
                    return Err(self.fail(cut));
                }
                // Nothing came for a slice: stop if the pace says so, and give the connection up
                // once it has been silent too long.
                ReadSlice::Silent(silent) => {
                    let now = (self.pace)();
                    if now == Pace::Stop {
                        return Err(self.fail(Cut::Stopped));
                    }
                    let joined = now == Pace::Full && heard_at != Pace::Full;
                    if silent >= STALL_TIMEOUT || (joined && silent >= JOIN_STALL) {
                        return Err(self.fail(Cut::Stalled));
                    }
                }
            }
        };
        if n == 0 {
            return Ok(0);
        }
        self.heard_at = Some(limit);
        if let Err(e) = self.partial.write_all(&buf[..n]) {
            let msg = err_write(&e);
            return Err(self.fail(Cut::Failed(msg)));
        }
        self.window.1 += n as u64;
        Ok(n)
    }
}

impl Read for Body<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        if self.cut.is_some() || buf.is_empty() {
            return Err(std::io::Error::other("engine download cut short"));
        }
        let n = if self.replay > 0 {
            let want = buf.len().min(self.replay.min(usize::MAX as u64) as usize);
            match self.partial.read(&mut buf[..want]) {
                Ok(0) => return Err(self.fail(Cut::Rejected(Fault::Corrupt))),
                Err(e) => return Err(self.fail(Cut::Failed(err_write(&e)))),
                Ok(n) => {
                    self.replay -= n as u64;
                    n
                }
            }
        } else {
            self.read_source(buf)?
        };
        if self.have + n as u64 > self.total {
            return Err(self.fail(Cut::Rejected(Fault::Corrupt)));
        }
        self.hasher.update(&buf[..n]);
        self.have += n as u64;
        if self.have >= self.last_notify + 256 * 1024 {
            self.last_notify = self.have;
            (self.progress)(self.have.max(self.resumed_at), self.total);
        }
        Ok(n)
    }
}

/// Where the archive's bytes come from.
enum Source {
    /// A `file:` source (a development build's package on this disk).
    File(File),
    /// The network, read on a thread of its own with a clock on its silence.
    Network(WatchedReader),
}

enum Opened {
    /// The source answers from the requested offset.
    From(Source),
    /// The source sends the whole archive again.
    Whole(Source),
}

fn open_source(url: &str, from: u64, low: &Arc<AtomicBool>) -> Result<Opened, Fault> {
    if let Some(path) = local_file_url_path(url) {
        let mut file = File::open(path).map_err(|_| Fault::NotPublished)?;
        file.seek(SeekFrom::Start(from)).map_err(|e| err_write(&e))?;
        return Ok(Opened::From(Source::File(file)));
    }
    let agent = agent(Duration::from_secs(30));
    match get_from(&agent, url, from) {
        Ok(resp) => {
            let resumed = from > 0 && resp.status().as_u16() == 206;
            // `bytes <start>-<end>/<total>`: the rest must start where the partial file ends.
            if resumed && content_range_start(&resp) != Some(from) {
                return Err(Fault::Unexpected { host: Fault::host(url) });
            }
            let low = low.clone();
            let mut background = false;
            let reader = WatchedReader::spawn(
                "opencode-browser-download",
                Box::new(resp.into_body().into_reader()),
                move || {
                    let want = low.load(Ordering::Relaxed);
                    if want != background {
                        background = want;
                        crate::background::set_background_priority(want);
                    }
                },
            )
            .map_err(|e| Fault::Write(format!("no thread to download on: {e}")))?;
            let reader = Source::Network(reader);
            Ok(if resumed || from == 0 { Opened::From(reader) } else { Opened::Whole(reader) })
        }
        // The server lost track of the partial file: start over.
        Err(ureq::Error::StatusCode(416)) if from > 0 => open_source(url, 0, low).map(|o| match o {
            Opened::From(r) | Opened::Whole(r) => Opened::Whole(r),
        }),
        Err(e) => Err(request_fault(url, e)),
    }
}

fn map_request_error(err: RequestError) -> Fault {
    match err {
        RequestError::Blocked { host, status } => Fault::Blocked { host, status },
        RequestError::Server { host, status } => Fault::Server { host, status },
        RequestError::Unreachable { host, why } => {
            let why = match why {
                NetReason::NotFound => Net::NotFound,
                NetReason::Refused => Net::Refused,
                NetReason::TimedOut => Net::TimedOut,
                NetReason::Secure => Net::Secure,
                NetReason::Proxy => Net::Proxy,
                NetReason::Other => Net::Other,
            };
            Fault::Unreachable { host, why }
        }
    }
}

/// A request's failure: refused, an error status, or why the server was out of reach.
pub(crate) fn request_fault(url: &str, err: ureq::Error) -> Fault {
    // The transport's own words, for the log a user can send.
    eprintln!("browser engine: {url}: {err}");
    map_request_error(classify_request_error(url, err))
}

/// A socket's failure before any of the archive came.
pub(crate) fn io_fault(url: &str, err: &std::io::Error) -> Fault {
    map_request_error(classify_io_error(url, err))
}
