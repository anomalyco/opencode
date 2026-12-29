//! Explicit state machine for async remote-workspace and artifact `oc-preview://` proxy streams.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};

use browser_policy::preview::{
    RangeSpec, mime_for_path, parse_content_range, parse_range, sanitize_content_type,
};
use cef::{Callback, ImplCallback, ImplResourceReadCallback, ResourceReadCallback};

use super::PreviewGrant;
use crate::output::Output;
use crate::wire::EngineMsg;

/// Maximum unread buffered bytes per in-flight remote/artifact proxy request (hard safety cap
/// above the host's 1 MiB byte-credit window).
const MAX_PROXY_QUEUE_BYTES: usize = 2 * 1024 * 1024;
/// Batch threshold for returning consumed preview bytes as `EngineMsg::PreviewCredit`.
const PREVIEW_CREDIT_BATCH_BYTES: usize = 256 * 1024;

/// Shared state between an in-flight async `ProxyResourceHandler` (CEF IO thread) and the
/// engine main thread receiving `HostMsg::PreviewResponse*` frames.
pub struct PendingProxy {
    pub req_id: u64,
    pub tab_id: u64,
    pub grant: Arc<PreviewGrant>,
    pub out_tx: Output,
    pub head_only: bool,
    /// For `PreviewKind::Remote`, verified workspace-relative path used to derive MIME strictly
    /// from extension (never trusting server-supplied `Content-Type`). `None` for artifacts.
    pub remote_rel: Option<String>,
    /// Canonical single-range header requested for this fetch (`None` for artifacts / non-ranged).
    pub requested_range: Option<String>,
    state: Mutex<ProxyPhase>,
}

pub struct ProxyHead {
    pub status: u16,
    pub mime: String,
    pub charset: Option<String>,
    pub content_length: Option<u64>,
    pub total_size: Option<u64>,
    pub content_range: Option<String>,
    pub range_start: Option<u64>,
}

struct RangeSlicer {
    upstream_length: Option<u64>,
    total_received: u64,
    skipped_initial: bool,
    skip_remaining: u64,
    remaining_to_deliver: Option<u64>,
}

impl RangeSlicer {
    fn range_done(&self) -> bool { self.remaining_to_deliver == Some(0) && self.skip_remaining == 0 }
    fn clean_eof(&self) -> bool {
        self.skip_remaining == 0
            && match self.remaining_to_deliver {
                Some(rem) => rem == 0,
                None => self.upstream_length.is_none_or(|cl| self.total_received == cl),
            }
    }

    fn slice_chunk<'a>(&mut self, mut slice: &'a [u8]) -> (&'a [u8], usize) {
        let raw_len = slice.len();
        if self.skip_remaining > 0 {
            let drop_n = (slice.len() as u64).min(self.skip_remaining) as usize;
            self.skip_remaining -= drop_n as u64;
            slice = &slice[drop_n..];
        }
        if let Some(rem) = self.remaining_to_deliver {
            let keep = (slice.len() as u64).min(rem) as usize;
            slice = &slice[..keep];
            self.remaining_to_deliver = Some(rem - keep as u64);
        }
        (slice, raw_len.saturating_sub(slice.len()))
    }
}

#[derive(Default)]
struct CreditBuffer {
    chunks: VecDeque<Vec<u8>>,
    queued_bytes: usize,
    unacked_bytes: usize,
}

impl CreditBuffer {
    fn push(&mut self, data: Vec<u8>, front: bool) {
        self.queued_bytes = self.queued_bytes.saturating_add(data.len());
        if front { self.chunks.push_front(data); } else { self.chunks.push_back(data); }
    }

    fn pop_front(&mut self) -> Option<Vec<u8>> {
        let chunk = self.chunks.pop_front()?;
        self.queued_bytes = self.queued_bytes.saturating_sub(chunk.len());
        Some(chunk)
    }

    fn ack(&mut self, bytes: usize, force: bool) -> usize {
        self.unacked_bytes = self.unacked_bytes.saturating_add(bytes);
        if force || self.unacked_bytes >= PREVIEW_CREDIT_BATCH_BYTES {
            std::mem::take(&mut self.unacked_bytes)
        } else {
            0
        }
    }

    fn discard(&mut self, mut left: u64) -> (u64, usize) {
        let mut dropped = 0usize;
        while left > 0 {
            let Some(mut front) = self.pop_front() else { break };
            let drop_n = (front.len() as u64).min(left) as usize;
            dropped = dropped.saturating_add(drop_n);
            left -= drop_n as u64;
            if drop_n < front.len() { self.push(front.split_off(drop_n), true); }
        }
        (left, dropped)
    }
}

pub struct WaitingRead {
    pub data_out: usize,
    pub max_len: usize,
    pub callback: ResourceReadCallback,
}

pub struct ProxyStream {
    pub head: ProxyHead,
    slicer: RangeSlicer,
    buffer: CreditBuffer,
    waiting_read: Option<WaitingRead>,
    /// `None` = receiving, `Some(true)` = clean EOF, `Some(false)` = upstream error.
    eof: Option<bool>,
    cancel_notified: bool,
}

pub enum ProxyPhase {
    AwaitingHead { open_cb: Option<Callback> },
    Streaming(Box<ProxyStream>),
    Canceled { notified: bool },
}

pub(super) struct HeadInput<'a> {
    pub ok: bool,
    pub status: u16,
    pub mime: &'a str,
    pub content_length: Option<u64>,
    pub content_range: Option<String>,
    pub head_only: bool,
    pub is_artifact: bool,
    pub remote_rel: Option<&'a str>,
    pub requested_range: Option<&'a str>,
}

pub(super) enum ProxyEvent<'a> {
    Cancel,
    Head(HeadInput<'a>),
    Chunk(Vec<u8>),
    End(bool),
    Open(Option<Callback>),
    Skip(i64),
    Read { data_out_addr: usize, max_len: usize, callback: Option<ResourceReadCallback> },
}

#[derive(Default)]
struct ProxyEffects {
    /// `(callback, continue_if_true_else_cancel)`.
    open_cb: Option<(Callback, bool)>,
    read_cb: Option<(ResourceReadCallback, i32)>,
    credit: usize,
    send_cancel: bool,
    remove_proxy: bool,
    sync_ret: i32,
    sync_bytes: i64,
}

impl ProxyEffects {
    fn sync(sync_ret: i32, sync_bytes: i64) -> Self { Self { sync_ret, sync_bytes, ..Default::default() } }
    fn err() -> Self { Self::sync(0, -2) }
    fn remove_cancel(send_cancel: bool) -> Self { Self { send_cancel, remove_proxy: true, ..Default::default() } }
}

fn cancel_phase(phase: &mut ProxyPhase, remove_proxy: bool) -> ProxyEffects {
    match std::mem::replace(phase, ProxyPhase::Canceled { notified: true }) {
        ProxyPhase::AwaitingHead { open_cb } => ProxyEffects {
            open_cb: open_cb.map(|c| (c, false)), send_cancel: true, remove_proxy, ..Default::default()
        },
        ProxyPhase::Streaming(s) => ProxyEffects {
            read_cb: s.waiting_read.map(|w| (w.callback, -2)),
            send_cancel: !s.cancel_notified, remove_proxy, ..Default::default()
        },
        ProxyPhase::Canceled { notified } => {
            ProxyEffects { send_cancel: !notified, remove_proxy, ..Default::default() }
        }
    }
}

fn validate_head(h: HeadInput<'_>, max_bytes: u64) -> Option<(ProxyHead, RangeSlicer)> {
    if !h.ok || h.content_length.is_some_and(|n| n > max_bytes) {
        return None;
    }
    let (mut eff_status, mut eff_cl, mut eff_cr) = (h.status, h.content_length, h.content_range);
    let (mut skip_remaining, mut remaining_to_deliver) = (0u64, None);
    let (total_size, range_start) = if h.is_artifact {
        // Upstream `serve.ts:25`: artifacts require strictly 200 OK.
        (h.status == 200).then_some((h.content_length, None))?
    } else {
        match h.status {
            200 if h.requested_range.is_some() => {
                // Server ignored `Range:` and answered `200 OK`: slice it into `206` (or `416`)
                // so CEF's `StreamReaderURLLoader` receives exact requested bytes.
                let total = h.content_length.filter(|&n| n <= max_bytes)?;
                match parse_range(h.requested_range, total) {
                    RangeSpec::Partial { start, length, content_range, .. } => {
                        (eff_status, eff_cl, eff_cr) = (206, Some(length), Some(content_range));
                        if !h.head_only {
                            (skip_remaining, remaining_to_deliver) = (start, Some(length));
                        }
                        (Some(total), Some(start))
                    }
                    RangeSpec::Unsatisfiable { content_range } => {
                        (eff_status, eff_cl, eff_cr) = (416, Some(0), Some(content_range));
                        (Some(0), None)
                    }
                    RangeSpec::Full { .. } => (Some(total), None),
                }
            }
            200 => (h.content_length, None),
            206 if h.requested_range.is_some() => {
                let (start, end, total) =
                    parse_content_range(eff_cr.as_deref()).filter(|t| t.2 <= max_bytes)?;
                let slice_len = end - start + 1;
                if !matches!(
                    parse_range(h.requested_range, total),
                    RangeSpec::Partial { start: ws, end: we, .. }
                        if start == ws && end <= we && h.content_length.is_none_or(|cl| cl == slice_len)
                ) {
                    return None;
                }
                eff_cl = Some(slice_len);
                if !h.head_only {
                    remaining_to_deliver = Some(slice_len);
                }
                (Some(total), Some(start))
            }
            416 if h.requested_range.is_some() => (Some(0), None),
            _ => return None,
        }
    };
    let (mime, charset) = if let Some(rel) = h.remote_rel {
        // Remote workspace files derive MIME strictly from extension (`serve.ts:78`).
        let (ext_mime, ext_cs) = mime_for_path(rel);
        (ext_mime.to_owned(), ext_cs.map(str::to_owned))
    } else {
        sanitize_content_type(h.mime)
    };
    Some((
        ProxyHead {
            status: eff_status, mime, charset, content_length: eff_cl, total_size,
            content_range: eff_cr, range_start,
        },
        RangeSlicer {
            upstream_length: h.content_length, total_received: 0, skipped_initial: false,
            skip_remaining, remaining_to_deliver,
        },
    ))
}

fn step_proxy(phase: &mut ProxyPhase, event: ProxyEvent<'_>, max_bytes: u64, revoked: bool) -> ProxyEffects {
    match event {
        ProxyEvent::Cancel => cancel_phase(phase, false),
        ProxyEvent::Head(h) => {
            if revoked || !matches!(phase, ProxyPhase::AwaitingHead { .. }) {
                return cancel_phase(phase, true);
            }
            let head_only = h.head_only;
            let upstream_status = h.status;
            let Some((head, slicer)) = validate_head(h, max_bytes) else {
                return cancel_phase(phase, true);
            };
            let no_body = head.status == 416 || head_only;
            // When an upstream `200 OK` ignores an unsatisfiable `Range` and is rewritten into a
            // synthetic `416`, the host is still streaming the `200` body; cancel immediately so
            // the host stops downloading instead of stalling on byte credits.
            let cancel_upstream = head.status == 416 && upstream_status == 200 && !head_only;
            let next = ProxyPhase::Streaming(Box::new(ProxyStream {
                head, slicer, buffer: CreditBuffer::default(), waiting_read: None,
                eof: no_body.then_some(true), cancel_notified: cancel_upstream,
            }));
            let open_cb = match std::mem::replace(phase, next) {
                ProxyPhase::AwaitingHead { open_cb } => open_cb,
                _ => None,
            };
            ProxyEffects {
                open_cb: open_cb.map(|c| (c, true)),
                send_cancel: cancel_upstream,
                remove_proxy: no_body,
                ..Default::default()
            }
        }
        ProxyEvent::Chunk(bytes) => {
            if revoked {
                return cancel_phase(phase, true);
            }
            if let ProxyPhase::Streaming(s) = phase {
                if s.eof.is_some() {
                    return ProxyEffects::remove_cancel(!std::mem::replace(&mut s.cancel_notified, true));
                }
                s.slicer.total_received = s.slicer.total_received.saturating_add(bytes.len() as u64);
                let over_len = s.slicer.upstream_length.is_some_and(|cl| s.slicer.total_received > cl);
                let over_cap = s.slicer.total_received > max_bytes;
                if !over_cap && !over_len {
                    let (slice, discarded) = s.slicer.slice_chunk(&bytes);
                    let range_done = s.slicer.range_done();
                    let queued_add = match &s.waiting_read {
                        Some(wait) => slice.len().saturating_sub(wait.max_len),
                        None => slice.len(),
                    };
                    let over_queue = s.buffer.queued_bytes.saturating_add(queued_add) > MAX_PROXY_QUEUE_BYTES;
                    if !over_queue {
                        let (read_cb, ack_bytes, force) = if slice.is_empty() {
                            let eof = (range_done && s.buffer.chunks.is_empty())
                                .then(|| s.waiting_read.take().map(|w| (w.callback, 0)))
                                .flatten();
                            (eof, discarded, s.buffer.chunks.is_empty() && s.waiting_read.is_some())
                        } else if let Some(wait) = s.waiting_read.take() {
                            let n = slice.len().min(wait.max_len);
                            // SAFETY: CEF guarantees `data_out` remains valid until `wait.callback.cont`
                            // runs or `cancel()` returns; `cancel()` acquires `self.state` first.
                            unsafe { std::ptr::copy_nonoverlapping(slice.as_ptr(), wait.data_out as *mut u8, n) };
                            if n < slice.len() { s.buffer.push(slice[n..].to_vec(), true); }
                            (Some((wait.callback, n as i32)), discarded + n, false)
                        } else {
                            s.buffer.push(slice.to_vec(), false);
                            (None, discarded, false)
                        };
                        return if range_done {
                            s.eof = Some(true);
                            let send = !std::mem::replace(&mut s.cancel_notified, true);
                            ProxyEffects { read_cb, ..ProxyEffects::remove_cancel(send) }
                        } else {
                            ProxyEffects { read_cb, credit: s.buffer.ack(ack_bytes, force), ..Default::default() }
                        };
                    }
                }
            }
            cancel_phase(phase, true)
        }
        ProxyEvent::End(ok) => match phase {
            ProxyPhase::Streaming(s) => {
                if s.eof.is_some() {
                    return ProxyEffects::default();
                }
                let end_ok = ok && !revoked && s.slicer.clean_eof();
                s.eof = Some(end_ok);
                if !end_ok {
                    s.buffer.chunks.clear();
                    s.buffer.queued_bytes = 0;
                }
                let read_cb = s.buffer.chunks.is_empty()
                    .then(|| s.waiting_read.take().map(|w| (w.callback, if end_ok { 0 } else { -2 })))
                    .flatten();
                ProxyEffects { read_cb, ..Default::default() }
            }
            ProxyPhase::AwaitingHead { .. } => {
                let mut fx = cancel_phase(phase, false);
                fx.send_cancel = false;
                fx
            }
            ProxyPhase::Canceled { .. } => ProxyEffects::default(),
        },
        ProxyEvent::Open(callback) => match phase {
            ProxyPhase::Streaming(_) if !revoked => ProxyEffects::sync(1, 1),
            ProxyPhase::AwaitingHead { open_cb } if !revoked => {
                *open_cb = callback;
                ProxyEffects::sync(1, 0)
            }
            _ => ProxyEffects { remove_proxy: true, ..ProxyEffects::sync(0, 1) },
        },
        ProxyEvent::Skip(bytes_to_skip) => {
            let ProxyPhase::Streaming(s) = phase else { return ProxyEffects::err() };
            if bytes_to_skip < 0 || revoked || s.head.status == 416 {
                return ProxyEffects::err();
            }
            if bytes_to_skip == 0 {
                return ProxyEffects::sync(1, 0);
            }
            let want = bytes_to_skip as u64;
            match s.head.status {
                // For `206 Partial Content`, accept ONLY the exact verified `Content-Range` start
                // offset once (the server already sliced at `range_start`); refuse any other skip.
                206 if !s.slicer.skipped_initial && s.head.range_start == Some(want) => {
                    s.slicer.skipped_initial = true;
                    ProxyEffects::sync(1, bytes_to_skip)
                }
                // On a `200 OK` response, actually discard `want` bytes from buffered & incoming
                // chunks so CEF never receives offset-0 bytes when skipping to an offset.
                200 if s.slicer.skip_remaining.saturating_add(want) <= max_bytes => {
                    let available = if s.eof.is_some() {
                        Some(s.buffer.queued_bytes as u64)
                    } else {
                        s.slicer.upstream_length.map(|cl| {
                            let unreceived = cl
                                .saturating_sub(s.slicer.total_received)
                                .saturating_sub(s.slicer.skip_remaining);
                            (s.buffer.queued_bytes as u64).saturating_add(unreceived)
                        })
                    };
                    if available.is_some_and(|avail| want > avail) {
                        return ProxyEffects::err();
                    }
                    let (left, dropped) = s.buffer.discard(want);
                    s.slicer.skip_remaining = s.slicer.skip_remaining.saturating_add(left);
                    let credit = if s.eof.is_none() && !s.cancel_notified {
                        s.buffer.ack(dropped, left > 0)
                    } else {
                        0
                    };
                    ProxyEffects { credit, ..ProxyEffects::sync(1, bytes_to_skip) }
                }
                _ => ProxyEffects::err(),
            }
        }
        ProxyEvent::Read { data_out_addr, max_len, callback } => {
            let ProxyPhase::Streaming(s) = phase else { return ProxyEffects::err() };
            if revoked { return ProxyEffects::err(); }
            if s.head.status == 416 { return ProxyEffects::sync(0, 0); }
            if !s.buffer.chunks.is_empty() {
                let mut copied = 0usize;
                while copied < max_len {
                    let Some(mut chunk) = s.buffer.pop_front() else { break };
                    let n = chunk.len().min(max_len - copied);
                    // SAFETY: CEF passes a writable buffer of at least `max_len` bytes, and
                    // `copied + n <= max_len`.
                    unsafe {
                        std::ptr::copy_nonoverlapping(
                            chunk.as_ptr(),
                            (data_out_addr as *mut u8).add(copied),
                            n,
                        );
                    }
                    copied += n;
                    if n < chunk.len() {
                        s.buffer.push(chunk.split_off(n), true);
                        break;
                    }
                }
                let credit = if s.eof.is_none() && !s.cancel_notified {
                    s.buffer.ack(copied, false)
                } else {
                    0
                };
                return ProxyEffects { credit, ..ProxyEffects::sync(1, copied as i64) };
            }
            if s.slicer.range_done() {
                return ProxyEffects::remove_cancel(!std::mem::replace(&mut s.cancel_notified, true));
            }
            if let Some(end_ok) = s.eof {
                return ProxyEffects::sync(0, if end_ok && s.slicer.clean_eof() { 0 } else { -2 });
            }
            let Some(cb) = callback else { return ProxyEffects::err() };
            s.waiting_read = Some(WaitingRead { data_out: data_out_addr, max_len, callback: cb });
            let credit = if !s.cancel_notified { s.buffer.ack(0, true) } else { 0 };
            ProxyEffects { credit, ..ProxyEffects::sync(1, 0) }
        }
    }
}

impl PendingProxy {
    pub fn new(
        req_id: u64, tab_id: u64, grant: Arc<PreviewGrant>, out_tx: Output,
        head_only: bool, remote_rel: Option<String>, requested_range: Option<String>,
    ) -> Arc<Self> {
        Arc::new(Self {
            req_id, tab_id, grant, out_tx, head_only, remote_rel, requested_range,
            state: Mutex::new(ProxyPhase::AwaitingHead { open_cb: None }),
        })
    }

    fn send_control(&self, bytes: usize, cancel: bool) {
        let _ = self.out_tx.send(EngineMsg::PreviewCredit {
            req_id: self.req_id, bytes: bytes.min(u32::MAX as usize) as u32, cancel,
        });
    }

    pub(super) fn step(&self, event: ProxyEvent<'_>) -> (i32, i64, bool) {
        let fx = {
            let mut phase = self.state.lock().unwrap();
            step_proxy(&mut phase, event, self.grant.kind.max_bytes(), self.grant.is_revoked())
        };
        if fx.send_cancel {
            self.send_control(0, true);
        } else if fx.credit > 0 {
            self.send_control(fx.credit, false);
        }
        if let Some((cb, want_cont)) = fx.open_cb {
            let cont = want_cont && !self.grant.is_revoked() && {
                let phase = self.state.lock().unwrap();
                matches!(&*phase, ProxyPhase::Streaming(_))
            };
            if cont { cb.cont(); } else { cb.cancel(); }
        }
        if let Some((cb, code)) = fx.read_cb { cb.cont(code); }
        (fx.sync_ret, fx.sync_bytes, fx.remove_proxy)
    }

    pub(super) fn with_head(&self, f: impl FnOnce(Option<&ProxyHead>)) {
        let phase = self.state.lock().unwrap();
        f(match &*phase {
            ProxyPhase::Streaming(s) => Some(&s.head),
            ProxyPhase::AwaitingHead { .. } | ProxyPhase::Canceled { .. } => None,
        });
    }

    pub fn cancel(&self) { self.step(ProxyEvent::Cancel); }

    /// Applies response headers; returns `true` if the proxy failed before `open()` and can be
    /// removed from `PreviewRegistry::proxies` immediately.
    pub fn deliver_head(
        &self, ok: bool, status: u16, mime: &str, content_length: Option<u64>, content_range: Option<String>,
    ) -> bool {
        self.step(ProxyEvent::Head(HeadInput {
            ok, status, mime, content_length, content_range,
            head_only: self.head_only,
            is_artifact: self.grant.is_artifact(),
            remote_rel: self.remote_rel.as_deref(),
            requested_range: self.requested_range.as_deref(),
        }))
        .2
    }

    /// Appends a chunk; returns `true` if the proxy overflowed/canceled and should be removed.
    pub fn deliver_chunk(&self, bytes: Vec<u8>) -> bool {
        !bytes.is_empty() && self.step(ProxyEvent::Chunk(bytes)).2
    }

    pub fn deliver_end(&self, ok: bool) { self.step(ProxyEvent::End(ok)); }
}
