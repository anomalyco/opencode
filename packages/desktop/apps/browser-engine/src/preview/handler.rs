//! `CefSchemeHandlerFactory` and async off-IO-thread `CefResourceHandler` implementations for
//! `oc-preview://`:
//! - `LocalFileResourceHandler`: performs ALL filesystem open/verify/seek/read syscalls off CEF's
//!   global IO thread on `PreviewIoPool`, verifies local files via pre-open intermediate-component
//!   walk + open-handle final path (`handle_path::open_verified_file`), and streams strictly from
//!   that verified `File` handle with `HEAD` + `Range` (`200`/`206`/`416`) + 8 security headers.
//! - `ProxyResourceHandler`: validates remote workspace & artifact URLs/scopes/methods/initiators,
//!   per-segment percent-encodes remote paths and validates single-range syntax before asking the
//!   desktop host over the private Unix socket (`EngineMsg::PreviewFetch`), derives remote MIME
//!   strictly from extension, and streams asynchronously with backpressure and disconnect cleanup.

use std::fs::File;
use std::io::{Read as _, Seek as _, SeekFrom};
use std::sync::{Arc, Mutex};

use browser_policy::preview::{
    ARTIFACT_CSP, CONNECTION_ALLOWLIST, RangeSpec, WORKSPACE_PREVIEW_CSP, artifact_resource,
    encode_rel_path, mime_for_path, normalize_range_header, parse_preview_url, parse_range,
    preview_allowed, root_is_windows,
};
use cef::rc::Rc as _;
use cef::{
    Browser, Callback, CefString, Frame, ImplCallback, ImplRequest, ImplRequestContext,
    ImplResourceHandler, ImplResourceReadCallback, ImplResourceSkipCallback, ImplResponse,
    ImplSchemeHandlerFactory, Request, RequestContext, ResourceHandler, ResourceReadCallback,
    ResourceSkipCallback, Response, SchemeHandlerFactory, WrapResourceHandler,
    WrapSchemeHandlerFactory, wrap_resource_handler, wrap_scheme_handler_factory,
};

use super::handle_path::{OpenOutcome, RootPin, open_verified_file};
use super::proxy::ProxyEvent;
use super::{PendingProxy, PreviewGrant, PreviewKind, PreviewRegistry};
use crate::output::Output;
use crate::wire::EngineMsg;

const LOCAL_READ_CHUNK_MAX: usize = 64 * 1024;

// Fail-closed `CefSchemeHandlerFactory` registered for `"file"` on the global `Default`
// `CefRequestContext` and every isolated context so raw `file://` requests are blocked engine-wide
// across main frames, sub-frames, subresources, `fetch`, and Web Workers (`notes/review-rd281.md`).
wrap_scheme_handler_factory! {
    struct FileSchemeBanFactory;
    impl SchemeHandlerFactory {
        fn create(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>, _request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            Some(FileSchemeDenyHandler::new())
        }
    }
}

wrap_resource_handler! {
    struct FileSchemeDenyHandler;
    impl ResourceHandler {
        fn open(
            &self, _request: Option<&mut Request>, handle_request: Option<&mut ::std::os::raw::c_int>,
            _callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            if let Some(h) = handle_request { *h = 1; }
            0
        }
        fn cancel(&self) {}
    }
}

/// Registers a fail-closed `"file"` scheme handler on `ctx` blocking all native `file://` loads.
pub fn ban_file_scheme(ctx: &RequestContext) {
    let mut factory = FileSchemeBanFactory::new();
    let ok = ctx.register_scheme_handler_factory(
        Some(&CefString::from("file")), Some(&CefString::from("")), Some(&mut factory),
    );
    if ok == 0 {
        eprintln!("browser-engine: register_scheme_handler_factory(file) returned 0");
    }
}

fn resolve_workspace_rel(
    grant: &PreviewGrant,
    out_tx: &Output,
    url: &str,
    browser_initiated: bool,
) -> Option<(String, bool)> {
    let (root, document, home, is_windows) = match &grant.kind {
        PreviewKind::Local { root, document, home, .. } => (root.as_str(), document.as_str(), home.as_deref(), cfg!(windows)),
        PreviewKind::Remote { root, document, home, .. } => (root.as_str(), document.as_str(), home.as_deref(), root_is_windows(root)),
        PreviewKind::Artifact { .. } => return None,
    };
    let Some((rel, _)) = parse_preview_url(url, &grant.grant_host, is_windows) else {
        grant.mark_denied(out_tx);
        return None;
    };
    let entry = rel == document && browser_initiated && grant.take_entry();
    if !preview_allowed(root, document, &rel, entry, home) {
        grant.mark_denied(out_tx);
        return None;
    }
    Some((rel, entry))
}

fn start_proxy_handler(
    grant: &Arc<PreviewGrant>,
    registry: &Arc<PreviewRegistry>,
    out_tx: &Output,
    remote_rel: Option<String>,
    range: Option<String>,
    path: String,
    method: String,
) -> Option<ResourceHandler> {
    let (req_id, proxy) = registry.register_proxy(
        grant.tab_id, grant.clone(), out_tx.clone(), method == "HEAD", remote_rel, range.clone(),
    )?;
    let _ = out_tx.send(EngineMsg::PreviewFetch {
        req_id, tab_id: grant.tab_id, kind: grant.kind.tag(), path, method, range,
    });
    Some(ProxyResourceHandler::new(req_id, proxy, registry.clone()))
}

wrap_scheme_handler_factory! {
    pub struct PreviewSchemeHandlerFactory {
        grant: Arc<PreviewGrant>,
        registry: Arc<PreviewRegistry>,
        out_tx: Output,
    }

    impl SchemeHandlerFactory {
        fn create(
            &self, _browser: Option<&mut Browser>, _frame: Option<&mut Frame>,
            _scheme_name: Option<&CefString>, request: Option<&mut Request>,
        ) -> Option<ResourceHandler> {
            let req = request?;
            if !self.grant.is_ready() { return None; }
            let req_id = req.identifier();
            if req_id == 0 {
                self.grant.mark_denied(&self.out_tx);
                return None;
            }
            let method = CefString::from(&req.method()).to_string().to_ascii_uppercase();
            if method != "GET" && method != "HEAD" { return None; }
            let url = CefString::from(&req.url()).to_string();
            // Fail closed: every `oc-preview://` request MUST have been validated and recorded by
            // `TabRequestHandler` or `ContextPool`'s `IsolatedContextHandler` (`frame == None` workers).
            let Some(rec) = self.grant.take_initiator(req_id).filter(|r| r.allowed) else {
                self.grant.mark_denied(&self.out_tx);
                return None;
            };
            let raw_range = {
                let raw = CefString::from(&req.header_by_name(Some(&CefString::from("Range")))).to_string();
                (!raw.trim().is_empty()).then_some(raw)
            };
            match &self.grant.kind {
                PreviewKind::Local { root, pin, document, home } => {
                    // Fast in-memory lexical gate on the IO thread; all disk syscalls run in `open()`
                    // on `PreviewIoPool` off CEF's IO thread.
                    let (rel, entry) = resolve_workspace_rel(&self.grant, &self.out_tx, &url, rec.browser_initiated)?;
                    let spec = LocalOpenSpec {
                        root: root.clone(), pin: pin.clone(), document: document.clone(), rel, entry,
                        home: home.clone(), head_only: method == "HEAD", range_header: raw_range,
                    };
                    Some(LocalFileResourceHandler::new(
                        self.grant.clone(), self.registry.clone(), self.out_tx.clone(),
                        Arc::new(Mutex::new(LocalPhase::Pending(Box::new(spec)))),
                    ))
                }
                PreviewKind::Remote { .. } => {
                    let (rel, _) = resolve_workspace_rel(&self.grant, &self.out_tx, &url, rec.browser_initiated)?;
                    // Per-segment percent-encode `rel` and validate single-range syntax before host fetch.
                    let encoded = encode_rel_path(&rel);
                    let range = normalize_range_header(raw_range.as_deref());
                    start_proxy_handler(&self.grant, &self.registry, &self.out_tx, Some(rel), range, encoded, method)
                }
                PreviewKind::Artifact { artifact_id } => {
                    let (_, route) = artifact_resource(&url, &self.grant.grant_host, artifact_id)?;
                    start_proxy_handler(&self.grant, &self.registry, &self.out_tx, None, None, route, method)
                }
            }
        }
    }
}

struct LocalOpenSpec {
    root: String,
    pin: RootPin,
    document: String,
    rel: String,
    entry: bool,
    home: Option<String>,
    head_only: bool,
    range_header: Option<String>,
}

struct LocalHead {
    status: i32,
    mime: &'static str,
    charset: Option<&'static str>,
    file_size: u64,
    advertised_len: u64,
    content_range: Option<String>,
    head_only: bool,
}

struct LocalReader {
    /// `None` only while an async `skip()` or `read()` job holds the `File` on `PreviewIoPool`.
    file: Option<File>,
    /// Reusable 64 KiB scratch buffer owned by the active stream to avoid per-chunk allocations.
    buf: Vec<u8>,
    offset: u64,
    remaining: u64,
}

struct LocalReady {
    head: LocalHead,
    /// `Some` iff the response has a readable body (`!head_only && status != 416`).
    body: Option<LocalReader>,
}

enum LocalPhase {
    Pending(Box<LocalOpenSpec>),
    Opening,
    Ready(Box<LocalReady>),
    Failed,
    Canceled,
}

enum LocalEvent {
    BeginOpen,
    OpenFinished { outcome: OpenOutcome, head_only: bool, range_header: Option<String> },
    BeginSkip(i64),
    SkipFinished { file: File, next_offset: u64, skip: u64, seek_ok: bool },
    BeginRead(u64),
    ReadFinished { file: File, buf: Vec<u8>, res: std::io::Result<usize>, data_out_addr: usize },
    Cancel,
}

enum LocalEffect {
    None,
    Open(Box<LocalOpenSpec>),
    OpenResult { ok: bool, notify_denied: bool },
    Skip { file: File, next_offset: u64, skip: u64 },
    Read { file: File, buf: Vec<u8>, want: usize },
    Sync(i64, i32),
}

fn ready_body(phase: &mut LocalPhase, failed: bool) -> Option<(&LocalHead, &mut LocalReader)> {
    if failed { return None; }
    let LocalPhase::Ready(r) = phase else { return None };
    let LocalReady { head, body } = &mut **r;
    body.as_mut().map(|b| (&*head, b))
}

fn step_local(phase: &mut LocalPhase, event: LocalEvent, revoked: bool) -> LocalEffect {
    match event {
        LocalEvent::Cancel => { *phase = LocalPhase::Canceled; LocalEffect::None }
        LocalEvent::BeginOpen => {
            if revoked || !matches!(phase, LocalPhase::Pending(_)) { return LocalEffect::None; }
            match std::mem::replace(phase, LocalPhase::Opening) {
                LocalPhase::Pending(spec) => LocalEffect::Open(spec),
                _ => LocalEffect::None,
            }
        }
        LocalEvent::OpenFinished { outcome, head_only, range_header } => match outcome {
            OpenOutcome::Opened { file, verified_rel, size } => {
                if revoked || !matches!(phase, LocalPhase::Opening) {
                    return LocalEffect::OpenResult { ok: false, notify_denied: false };
                }
                let (status, content_range, advertised_len) =
                    match parse_range(range_header.as_deref(), size) {
                        RangeSpec::Full { length } => (200, None, length),
                        RangeSpec::Partial { length, content_range, .. } => (206, Some(content_range), length),
                        RangeSpec::Unsatisfiable { content_range } => (416, Some(content_range), 0),
                    };
                let (mime, charset) = mime_for_path(&verified_rel);
                let head = LocalHead {
                    status, mime, charset, file_size: size, advertised_len, content_range, head_only,
                };
                let body = (!head_only && status != 416)
                    .then_some(LocalReader { file: Some(file), buf: Vec::new(), offset: 0, remaining: advertised_len });
                *phase = LocalPhase::Ready(Box::new(LocalReady { head, body }));
                LocalEffect::OpenResult { ok: true, notify_denied: false }
            }
            OpenOutcome::Denied | OpenOutcome::Missing => {
                if matches!(phase, LocalPhase::Opening) { *phase = LocalPhase::Failed; }
                LocalEffect::OpenResult { ok: false, notify_denied: matches!(outcome, OpenOutcome::Denied) }
            }
        },
        LocalEvent::BeginSkip(bytes_to_skip) => {
            if bytes_to_skip < 0 || revoked { return LocalEffect::Sync(-2, 0); }
            let LocalPhase::Ready(r) = phase else { return LocalEffect::Sync(-2, 0) };
            if r.head.status == 416 { return LocalEffect::Sync(-2, 0); }
            if r.head.head_only || bytes_to_skip == 0 { return LocalEffect::Sync(bytes_to_skip, 1); }
            let skip = bytes_to_skip as u64;
            let Some(body) = r.body.as_mut() else { return LocalEffect::Sync(-2, 0) };
            let Some(next_offset) = body.offset.checked_add(skip).filter(|&o| o <= r.head.file_size) else {
                return LocalEffect::Sync(-2, 0);
            };
            let Some(file) = body.file.take() else { return LocalEffect::Sync(-2, 0) };
            LocalEffect::Skip { file, next_offset, skip }
        }
        LocalEvent::SkipFinished { file, next_offset, skip, seek_ok } => {
            let Some((head, body)) = ready_body(phase, revoked || !seek_ok) else {
                return LocalEffect::Sync(-2, 0);
            };
            body.file = Some(file);
            body.offset = next_offset;
            body.remaining = head.advertised_len.min(head.file_size.saturating_sub(next_offset));
            LocalEffect::Sync(skip as i64, 1)
        }
        LocalEvent::BeginRead(max_len) => {
            if revoked { return LocalEffect::Sync(-2, 0); }
            match phase {
                LocalPhase::Canceled => LocalEffect::Sync(-2, 0),
                LocalPhase::Ready(r) => {
                    if r.head.head_only || r.head.status == 416 { return LocalEffect::Sync(0, 0); }
                    let Some(body) = r.body.as_mut() else { return LocalEffect::Sync(0, 0) };
                    if body.remaining == 0 {
                        body.file = None;
                        body.buf.clear();
                        body.buf.shrink_to_fit();
                        return LocalEffect::Sync(0, 0);
                    }
                    let want = max_len.min(body.remaining).min(LOCAL_READ_CHUNK_MAX as u64) as usize;
                    let Some(file) = body.file.take() else { return LocalEffect::Sync(-2, 0) };
                    let buf = std::mem::take(&mut body.buf);
                    LocalEffect::Read { file, buf, want }
                }
                LocalPhase::Pending(_) | LocalPhase::Opening | LocalPhase::Failed => LocalEffect::Sync(0, 0),
            }
        }
        LocalEvent::ReadFinished { file, buf, res, data_out_addr } => {
            let Some((_, body)) = ready_body(phase, revoked) else { return LocalEffect::Sync(-2, 0) };
            match res {
                Ok(0) => {
                    // `BeginRead` only schedules a read when `body.remaining > 0`, so OS EOF here
                    // means the file shrank/truncated before delivering all advertised bytes.
                    let code = if body.remaining > 0 { -2 } else { 0 };
                    body.remaining = 0;
                    body.file = None;
                    LocalEffect::Sync(code, 0)
                }
                Ok(n) => {
                    // SAFETY: `LocalPhase::Ready` under mutex guarantees `cancel()` has not run,
                    // so CEF's `data_out` buffer of at least `bytes_to_read >= want >= n` bytes is valid.
                    unsafe { std::ptr::copy_nonoverlapping(buf.as_ptr(), data_out_addr as *mut u8, n) };
                    body.offset = body.offset.saturating_add(n as u64);
                    body.remaining = body.remaining.saturating_sub(n as u64);
                    if body.remaining > 0 {
                        body.file = Some(file);
                        body.buf = buf;
                    }
                    LocalEffect::Sync(n as i64, 1)
                }
                Err(_) => { body.file = None; LocalEffect::Sync(-2, 0) }
            }
        }
    }
}

fn step_local_locked(state: &Mutex<LocalPhase>, event: LocalEvent, revoked: bool) -> LocalEffect {
    let mut phase = state.lock().unwrap();
    step_local(&mut phase, event, revoked)
}

fn spawn_local_io(
    registry: &PreviewRegistry,
    grant: &Arc<PreviewGrant>,
    state: &Arc<Mutex<LocalPhase>>,
    on_panic: impl FnOnce() + Send + 'static,
    job: impl FnOnce(Arc<Mutex<LocalPhase>>, Arc<PreviewGrant>) + Send + 'static,
) -> bool {
    let (state_job, grant_job, state_panic) = (state.clone(), grant.clone(), state.clone());
    registry.io().try_spawn_for(
        grant,
        move || {
            let mut st = state_panic.lock().unwrap_or_else(|e| e.into_inner());
            step_local(&mut st, LocalEvent::Cancel, true);
            drop(st);
            on_panic();
        },
        move || job(state_job, grant_job),
    )
}

wrap_resource_handler! {
    struct LocalFileResourceHandler {
        grant: Arc<PreviewGrant>,
        registry: Arc<PreviewRegistry>,
        out_tx: Output,
        state: Arc<Mutex<LocalPhase>>,
    }

    impl ResourceHandler {
        fn open(
            &self, _request: Option<&mut Request>,
            handle_request: Option<&mut ::std::os::raw::c_int>, callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            let fail = |h: Option<&mut ::std::os::raw::c_int>| { if let Some(h) = h { *h = 1; } 0 };
            if self.grant.is_revoked() { return fail(handle_request); }
            let (LocalEffect::Open(spec), Some(cb)) =
                (step_local_locked(&self.state, LocalEvent::BeginOpen, false), callback.cloned())
            else {
                return fail(handle_request);
            };
            let (out_tx, cb_panic) = (self.out_tx.clone(), cb.clone());
            let spawned = spawn_local_io(
                &self.registry, &self.grant, &self.state, move || cb_panic.cancel(),
                move |state, grant| {
                    let active = !grant.is_revoked() && {
                        let st = state.lock().unwrap();
                        matches!(&*st, LocalPhase::Opening)
                    };
                    if !active { cb.cancel(); return; }
                    let outcome = open_verified_file(
                        &spec.root, &spec.pin, &spec.document, &spec.rel, spec.entry, spec.home.as_deref(),
                    );
                    let ev = LocalEvent::OpenFinished {
                        outcome, head_only: spec.head_only, range_header: spec.range_header,
                    };
                    match step_local_locked(&state, ev, grant.is_revoked()) {
                        LocalEffect::OpenResult { ok: true, .. } => cb.cont(),
                        LocalEffect::OpenResult { notify_denied, .. } => {
                            if notify_denied { grant.mark_denied(&out_tx); }
                            cb.cancel();
                        }
                        _ => cb.cancel(),
                    }
                },
            );
            if !spawned { return fail(handle_request); }
            if let Some(h) = handle_request { *h = 0; }
            1
        }

        fn response_headers(
            &self, response: Option<&mut Response>, response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            let phase = self.state.lock().unwrap();
            let meta = match &*phase {
                LocalPhase::Ready(r) => {
                    // Report full file length on 200/206 so CEF's Range bounds check matches the
                    // file; `read()` immediately returns 0 on HEAD / 416.
                    let len = if r.head.status == 416 {
                        0
                    } else if r.head.head_only {
                        i64::try_from(r.head.advertised_len).unwrap_or(0)
                    } else {
                        i64::try_from(r.head.file_size).unwrap_or(-1)
                    };
                    Some(ResponseMeta {
                        status: r.head.status, mime: r.head.mime, charset: r.head.charset,
                        content_length: Some(r.head.advertised_len),
                        content_range: r.head.content_range.as_deref(), response_length: len,
                    })
                }
                _ => None,
            };
            apply_response_headers(response, response_length, false, "Not Found", meta);
        }

        fn skip(
            &self, bytes_to_skip: i64, bytes_skipped: Option<&mut i64>,
            callback: Option<&mut ResourceSkipCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(out_s) = bytes_skipped else { return 0 };
            let (file, next_offset, skip) = match step_local_locked(
                &self.state, LocalEvent::BeginSkip(bytes_to_skip), self.grant.is_revoked(),
            ) {
                LocalEffect::Sync(bytes, ret) => { *out_s = bytes; return ret; }
                LocalEffect::Skip { file, next_offset, skip } => (file, next_offset, skip),
                _ => { *out_s = -2; return 0; }
            };
            let Some(cb) = callback.cloned() else { *out_s = -2; return 0; };
            let cb_panic = cb.clone();
            let spawned = spawn_local_io(
                &self.registry, &self.grant, &self.state, move || cb_panic.cont(-2),
                move |state, grant| {
                    let mut file = file;
                    let seek_ok = file.seek(SeekFrom::Start(next_offset)).is_ok();
                    let ev = LocalEvent::SkipFinished { file, next_offset, skip, seek_ok };
                    if let LocalEffect::Sync(code, _) = step_local_locked(&state, ev, grant.is_revoked()) {
                        cb.cont(code);
                    }
                },
            );
            if !spawned { *out_s = -2; return 0; }
            *out_s = 0;
            1
        }

        fn read(
            &self, data_out: *mut u8, bytes_to_read: ::std::os::raw::c_int,
            bytes_read: Option<&mut ::std::os::raw::c_int>, callback: Option<&mut ResourceReadCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(out_n) = bytes_read else { return 0 };
            if self.grant.is_revoked() || data_out.is_null() || bytes_to_read <= 0 {
                *out_n = if self.grant.is_revoked() { -2 } else { 0 };
                return 0;
            }
            let (file, buf, want) = match step_local_locked(&self.state, LocalEvent::BeginRead(bytes_to_read as u64), false) {
                LocalEffect::Sync(bytes, ret) => { *out_n = bytes as i32; return ret; }
                LocalEffect::Read { file, buf, want } => (file, buf, want),
                _ => { *out_n = 0; return 0; }
            };
            let Some(cb) = callback.cloned() else { *out_n = -2; return 0; };
            let (data_out_addr, cb_panic) = (data_out as usize, cb.clone());
            let spawned = spawn_local_io(
                &self.registry, &self.grant, &self.state, move || cb_panic.cont(-2),
                move |state, grant| {
                    let mut file = file;
                    let mut buf = buf;
                    if buf.len() < want {
                        buf.resize(want, 0);
                    }
                    let res = loop {
                        match file.read(&mut buf[..want]) {
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            other => break other,
                        }
                    };
                    // Hold `state` mutex across the `data_out` copy inside `step_local` so `cancel()`
                    // cannot return to CEF until any in-flight write finishes (zero UAF risk).
                    let ev = LocalEvent::ReadFinished { file, buf, res, data_out_addr };
                    if let LocalEffect::Sync(code, _) = step_local_locked(&state, ev, grant.is_revoked()) {
                        cb.cont(code as i32);
                    }
                },
            );
            if !spawned { *out_n = -2; return 0; }
            *out_n = 0;
            1
        }

        fn cancel(&self) {
            let mut phase = self.state.lock().unwrap_or_else(|e| e.into_inner());
            step_local(&mut phase, LocalEvent::Cancel, true);
        }
    }
}

wrap_resource_handler! {
    struct ProxyResourceHandler {
        req_id: u64,
        proxy: Arc<PendingProxy>,
        registry: Arc<PreviewRegistry>,
    }

    impl ResourceHandler {
        fn open(
            &self, _request: Option<&mut Request>,
            handle_request: Option<&mut ::std::os::raw::c_int>, callback: Option<&mut Callback>,
        ) -> ::std::os::raw::c_int {
            let (ret, handle, remove) = self.proxy.step(ProxyEvent::Open(callback.cloned()));
            if remove { self.registry.remove_proxy(self.req_id); }
            if let Some(h) = handle_request { *h = handle as i32; }
            ret
        }

        fn response_headers(
            &self, response: Option<&mut Response>, response_length: Option<&mut i64>,
            _redirect_url: Option<&mut CefString>,
        ) {
            self.proxy.with_head(|head| {
                let meta = head.map(|h| {
                    // On 206 Partial Content, report the total resource size (`total_size` parsed
                    // from `Content-Range`) so CEF's `StreamReaderURLLoader` bounds check passes.
                    let len = if h.status == 416 {
                        0
                    } else if h.status == 206 {
                        h.total_size.and_then(|n| i64::try_from(n).ok()).unwrap_or(-1)
                    } else {
                        h.content_length.and_then(|n| i64::try_from(n).ok()).unwrap_or(-1)
                    };
                    ResponseMeta {
                        status: h.status as i32, mime: h.mime.as_str(), charset: h.charset.as_deref(),
                        content_length: h.content_length, content_range: h.content_range.as_deref(),
                        response_length: len,
                    }
                });
                apply_response_headers(response, response_length, self.proxy.grant.is_artifact(), "Error", meta);
            });
        }

        fn skip(
            &self, bytes_to_skip: i64, bytes_skipped: Option<&mut i64>,
            _callback: Option<&mut ResourceSkipCallback>,
        ) -> ::std::os::raw::c_int {
            let (ret, skipped, _) = self.proxy.step(ProxyEvent::Skip(bytes_to_skip));
            if let Some(s) = bytes_skipped { *s = skipped; }
            ret
        }

        fn read(
            &self, data_out: *mut u8, bytes_to_read: ::std::os::raw::c_int,
            bytes_read: Option<&mut ::std::os::raw::c_int>, callback: Option<&mut ResourceReadCallback>,
        ) -> ::std::os::raw::c_int {
            let Some(out_n) = bytes_read else { return 0 };
            if self.proxy.head_only || data_out.is_null() || bytes_to_read <= 0 {
                *out_n = 0;
                return 0;
            }
            let (ret, bytes, remove) = self.proxy.step(ProxyEvent::Read {
                data_out_addr: data_out as usize, max_len: bytes_to_read as usize, callback: callback.cloned(),
            });
            if remove { self.registry.remove_proxy(self.req_id); }
            *out_n = bytes as i32;
            ret
        }

        fn cancel(&self) {
            self.proxy.cancel();
            self.registry.remove_proxy(self.req_id);
        }
    }
}

struct ResponseMeta<'a> {
    status: i32,
    mime: &'a str,
    charset: Option<&'a str>,
    content_length: Option<u64>,
    content_range: Option<&'a str>,
    response_length: i64,
}

/// Applies status, MIME, length, and the full preview defense-in-depth response headers to every
/// `oc-preview://` response (documents, scripts, styles, workers, and assets alike).
fn apply_response_headers(
    response: Option<&mut Response>,
    response_length: Option<&mut i64>,
    is_artifact: bool,
    fallback_text: &str,
    meta: Option<ResponseMeta<'_>>,
) {
    let Some(resp) = response else { return };
    let meta = meta.unwrap_or(ResponseMeta {
        status: 404, mime: "application/octet-stream", charset: None,
        content_length: (fallback_text == "Not Found").then_some(0), content_range: None,
        response_length: if fallback_text == "Not Found" { 0 } else { -1 },
    });
    let status_text = match meta.status {
        200 => "OK",
        206 => "Partial Content",
        416 => "Range Not Satisfiable",
        _ => fallback_text,
    };
    resp.set_status(meta.status);
    resp.set_status_text(Some(&CefString::from(status_text)));
    resp.set_mime_type(Some(&CefString::from(meta.mime)));
    if let Some(cs) = meta.charset {
        resp.set_charset(Some(&CefString::from(cs)));
    }
    let set = |k: &str, v: &str| {
        resp.set_header_by_name(Some(&CefString::from(k)), Some(&CefString::from(v)), 1);
    };
    set("Content-Security-Policy", if is_artifact { ARTIFACT_CSP } else { WORKSPACE_PREVIEW_CSP });
    set("Connection-Allowlist", CONNECTION_ALLOWLIST);
    set("Cross-Origin-Resource-Policy", "same-origin");
    set("X-DNS-Prefetch-Control", "off");
    set("Referrer-Policy", "no-referrer");
    set("Cache-Control", "no-store");
    set("X-Content-Type-Options", "nosniff");
    if !is_artifact { set("Accept-Ranges", "bytes"); }
    if let Some(len) = meta.content_length { set("Content-Length", &len.to_string()); }
    if let Some(cr) = meta.content_range { set("Content-Range", cr); }
    if let Some(len) = response_length { *len = meta.response_length; }
}
