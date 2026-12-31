//! Serialized per-tab `Input.*` guard for `HostMsg::TypedCdpCall`, `HostMsg::CdpCall`, and
//! `HostMsg::DropFiles`, matching official's `dispatchInput` (`packages/gui-plugins/src/browser/chromium.ts:2503-2584`,
//! `edacc868`) 1:1 on every pointer/drag/key event with Chromium scroll-offset + device-emulation
//! scale verification, scoped frame revisions, inherited-grant checks, and deadlock-free
//! crash/detach/timeout cleanup.

use std::collections::{HashMap, VecDeque};
use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use cef::{Browser, BrowserHost, CefString, ImplBrowser, ImplBrowserHost, ImplFrame};
use serde_json::{Value, json};

use crate::cdp_ledger::CdpPending;
use crate::engine::{Surface, classify_surface};
use crate::frame_authority::{
    Access, EXTENSION_FRAME, EngineCdpLedger, Reach, UNAVAILABLE_FRAME, UNPREPARED, input_document,
};
use crate::output::Output;
use crate::permissions::{INHERITED_PERMISSION_MSG, PermissionTracker};
use crate::prompts::TabPrompts;
use crate::wire::{EngineMsg, TabSnapshot};

const MAX_QUEUED: usize = 64;
const MAX_FRAME_DEPTH: usize = 64;
const PROBE_TIMEOUT: Duration = Duration::from_secs(5);
const CHANGED: &str = "Input target changed or could not be verified. Take a fresh snapshot and use the page outside extension UI.";
const COVERED: &str = "The user is answering a prompt over this page. Wait for them, or use another tab; no input was sent.";
const WHOLE_TAB: &str = "Agent browser tools cannot read or act on extension pages or tabs with extension frames.";
const UNSUPPORTED_INPUT: &str = "Unsupported Input DevTools method.";

pub(crate) struct InputCall {
    pub request_id: u64,
    pub method: String,
    pub params: Value,
    /// When `true` (e.g. `dragEnter`/`dragOver` inside `DropFiles`), success emits no `CdpResponse`,
    /// while failure immediately fails `request_id` and drops all queued calls sharing `group_id`.
    pub silent: bool,
    pub group_id: u64,
}

impl InputCall {
    pub(crate) fn single(request_id: u64, method: String, params: Value) -> Self {
        Self { request_id, method, params, silent: false, group_id: 0 }
    }
}

#[derive(Clone, Copy)]
struct ViewportMetrics {
    page_x: f64,
    page_y: f64,
    offset_x: f64,
    offset_y: f64,
}

impl ViewportMetrics {
    fn parse(val: &Value) -> Option<Self> {
        let vp = val.get("cssVisualViewport").or_else(|| val.get("cssLayoutViewport"))?;
        let page_x = vp.get("pageX").and_then(Value::as_f64).unwrap_or(0.0);
        let page_y = vp.get("pageY").and_then(Value::as_f64).unwrap_or(0.0);
        let offset_x = vp.get("offsetX").and_then(Value::as_f64).unwrap_or(0.0);
        let offset_y = vp.get("offsetY").and_then(Value::as_f64).unwrap_or(0.0);
        (page_x.is_finite() && page_y.is_finite() && offset_x.is_finite() && offset_y.is_finite())
            .then_some(Self { page_x, page_y, offset_x, offset_y })
    }

    fn matches(self, other: Self) -> bool {
        (self.page_x - other.page_x).abs() < 0.5
            && (self.page_y - other.page_y).abs() < 0.5
            && (self.offset_x - other.offset_x).abs() < 0.5
            && (self.offset_y - other.offset_y).abs() < 0.5
    }
}

struct ProbeBase {
    call: InputCall,
    start_excl_rev: u64,
    rx: f64,
    ry: f64,
    scale1: f64,
}

#[derive(Clone, Copy)]
struct HitTarget {
    vp1: ViewportMetrics,
    doc_x: i64,
    doc_y: i64,
}

struct VerifiedFrame {
    start_frame_rev: u64,
    backend_id: i64,
    frame_id: String,
}

enum ProbeStep {
    Metrics1,
    Hit1(HitTarget),
    Describe { hit: HitTarget, frame: VerifiedFrame, session: Option<String> },
    /// Batched second check (1 round trip): `Page.getLayoutMetrics` + `DOM.getNodeForLocation`
    /// verifying scroll, emulation scale, node identity, and scoped revisions (#444 Blockers #1 & #2).
    Verify2 {
        vp1: ViewportMetrics,
        frame: VerifiedFrame,
        metrics2_id: i32,
        hit2_id: i32,
        metrics2: Option<Result<ViewportMetrics, ()>>,
        hit2: Option<Result<(i64, String), ()>>,
    },
}

enum OpKind {
    Probe { base: ProbeBase, step: ProbeStep },
    Dispatched { request_id: u64, silent: bool, group_id: u64 },
}

impl OpKind {
    fn request_id(&self) -> u64 {
        match self {
            Self::Probe { base, .. } => base.call.request_id,
            Self::Dispatched { request_id, .. } => *request_id,
        }
    }

    fn group_id(&self) -> u64 {
        match self {
            Self::Probe { base, .. } => base.call.group_id,
            Self::Dispatched { group_id, .. } => *group_id,
        }
    }

    fn is_probe(&self) -> bool {
        matches!(self, Self::Probe { .. })
    }
}

struct ActiveOp {
    msg_ids: Vec<i32>,
    started_at: Instant,
    kind: OpKind,
}

impl ActiveOp {
    fn matches_id(&self, msg_id: i32) -> bool {
        self.msg_ids.contains(&msg_id)
    }
}

struct QueuedBatch {
    messages: Vec<(i32, String)>,
    kind: OpKind,
}

#[derive(Clone, Copy)]
struct TabEnv<'a> {
    browser: Option<&'a Browser>,
    is_popup: bool,
    isolated: bool,
    is_preview: bool,
    snap: &'a Mutex<TabSnapshot>,
    prompts: &'a TabPrompts,
    permissions: &'a PermissionTracker,
    ledger: &'a Mutex<EngineCdpLedger>,
    emulation_scale: &'a AtomicU32,
    next_cdp_id: &'a AtomicI32,
}

impl TabEnv<'_> {
    fn cdp_req(&self, method: &str, params: Value, session: Option<&str>) -> (i32, String) {
        let id = self.next_cdp_id.fetch_add(1, Ordering::Relaxed);
        let mut req = json!({ "id": id, "method": method, "params": params });
        if let Some(sid) = session {
            req["sessionId"] = Value::String(sid.to_owned());
        }
        (id, req.to_string())
    }

    fn hit_req(&self, doc_x: i64, doc_y: i64) -> (i32, String) {
        self.cdp_req("DOM.getNodeForLocation", json!({ "x": doc_x, "y": doc_y, "ignorePointerEventsNone": false }), None)
    }

    fn dispatch_batch(&self, call: &mut InputCall) -> QueuedBatch {
        QueuedBatch {
            messages: vec![self.cdp_req(&call.method, call.params.take(), None)],
            kind: OpKind::Dispatched { request_id: call.request_id, silent: call.silent, group_id: call.group_id },
        }
    }

    fn has_inherited_grant(&self, ledger: &EngineCdpLedger, frame_id: Option<&str>) -> bool {
        if self.isolated || self.is_preview || !self.prompts.agent_driven.load(Ordering::Acquire) {
            return false;
        }
        let check = |o: &str| self.permissions.has_inherited_default_grant(o);
        ledger.granted_origin(&Reach::WholeTab, &check).is_some()
            || frame_id.is_some_and(|fid| ledger.granted_origin(&Reach::Frames(vec![fid.to_owned()]), &check).is_some())
    }

    fn main_input_ok(&self) -> bool {
        let Some(frame) = self.browser.and_then(|b| b.main_frame()) else { return false };
        let url = CefString::from(&frame.url()).to_string();
        input_document(&url, "") && self.ledger.lock().unwrap().main_frame_input_ok()
    }
}

fn send_fail(tab_id: u64, request_id: u64, msg: &str, out_tx: &Output) {
    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok: false, result: json!({ "message": msg }) });
}

#[derive(Default)]
pub(crate) struct InputGuard {
    active: Option<ActiveOp>,
    pending_send: Option<QueuedBatch>,
    queue: VecDeque<InputCall>,
    next_group_id: u64,
}

impl InputGuard {
    pub(crate) fn alloc_group_id(&mut self) -> u64 {
        self.next_group_id = self.next_group_id.wrapping_add(1).max(1);
        self.next_group_id
    }

    pub(crate) fn enqueue(&mut self, call: InputCall) -> Result<(), &'static str> {
        self.enqueue_group(vec![call])
    }

    /// Atomically enqueues a multi-step input group (e.g. `DropFiles`'s 3 drag events) or rejects
    /// all of them without leaving orphan steps queued (READER-12 Round-2 Should-Fix #4).
    pub(crate) fn enqueue_group(&mut self, calls: Vec<InputCall>) -> Result<(), &'static str> {
        if self.queue.len().saturating_add(calls.len()) > MAX_QUEUED {
            return Err("Too many queued input commands on this tab.");
        }
        self.queue.extend(calls);
        Ok(())
    }

    pub(crate) fn active_request_id(&self, msg_id: i32) -> Option<u64> {
        self.active.as_ref().filter(|op| op.matches_id(msg_id)).map(|op| op.kind.request_id())
    }

    /// Whether an in-flight input target probe is awaiting its CDP reply (or `PROBE_TIMEOUT`).
    pub(crate) fn has_active_probe(&self) -> bool {
        self.active.as_ref().is_some_and(|op| op.kind.is_probe())
    }

    fn abort_active_if(
        &mut self,
        tab_id: u64,
        out_tx: &Output,
        reason: Option<&str>,
        pred: impl FnOnce(&ActiveOp) -> bool,
    ) -> (Vec<i32>, bool) {
        if !self.active.as_ref().is_some_and(pred) {
            return (Vec::new(), false);
        }
        let op = self.active.take().unwrap();
        if let Some(msg) = reason {
            send_fail(tab_id, op.kind.request_id(), msg, out_tx);
        }
        self.drop_group(op.kind.group_id());
        (op.msg_ids, !self.queue.is_empty())
    }

    pub(crate) fn abort_msg_id(&mut self, tab_id: u64, msg_id: i32, out_tx: &Output, reason: Option<&str>) -> (Vec<i32>, bool) {
        self.abort_active_if(tab_id, out_tx, reason, |op| op.matches_id(msg_id))
    }

    /// Aborts an in-flight `ProbeStep::Describe` targeting a detached OOPIF (`#444` Blocker #5).
    pub(crate) fn abort_session(&mut self, tab_id: u64, detached_sid: &str, out_tx: &Output) -> (Vec<i32>, bool) {
        self.abort_active_if(tab_id, out_tx, Some(CHANGED), |op| {
            matches!(&op.kind, OpKind::Probe { step: ProbeStep::Describe { session: Some(s), .. }, .. } if s == detached_sid)
        })
    }

    /// Fails all in-flight and queued calls (e.g. on renderer crash; READER-12 #444 Blocker #5).
    pub(crate) fn reset_all(&mut self, tab_id: u64, out_tx: &Output, reason: &str) {
        let mut failed_reqs = Vec::new();
        if let Some(op) = self.active.take() {
            failed_reqs.push(op.kind.request_id());
        }
        if let Some(pending) = self.pending_send.take() {
            failed_reqs.push(pending.kind.request_id());
        }
        while let Some(call) = self.queue.pop_front() {
            if !failed_reqs.contains(&call.request_id) {
                failed_reqs.push(call.request_id);
            }
        }
        for request_id in failed_reqs {
            send_fail(tab_id, request_id, reason, out_tx);
        }
    }

    fn drop_group(&mut self, group_id: u64) {
        if group_id != 0 {
            self.queue.retain(|c| c.group_id != group_id);
        }
    }

    fn activate(&mut self, batch: QueuedBatch) -> (u64, u64, Vec<(i32, String)>) {
        let msg_ids = batch.messages.iter().map(|(id, _)| *id).collect();
        let (req_id, gid) = (batch.kind.request_id(), batch.kind.group_id());
        self.active = Some(ActiveOp { msg_ids, started_at: Instant::now(), kind: batch.kind });
        (req_id, gid, batch.messages)
    }

    /// Advances the active input guard on its CDP reply inside `TabCdpObserver` (NEVER sends to
    /// CEF directly; queues `pending_send` and returns `true` when [`pump`] should run).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn on_reply(
        &mut self,
        tab_id: u64,
        msg_id: i32,
        ok: bool,
        val: Value,
        browser: Option<&Browser>,
        is_popup: bool,
        isolated: bool,
        is_preview: bool,
        snap: &Mutex<TabSnapshot>,
        prompts: &TabPrompts,
        permissions: &PermissionTracker,
        ledger: &Mutex<EngineCdpLedger>,
        emulation_scale: &AtomicU32,
        next_cdp_id: &AtomicI32,
        out_tx: &Output,
    ) -> bool {
        let Some(mut op) = self.active.take() else { return false };
        if !op.matches_id(msg_id) {
            self.active = Some(op);
            return false;
        }
        let env = TabEnv { browser, is_popup, isolated, is_preview, snap, prompts, permissions, ledger, emulation_scale, next_cdp_id };
        match op.kind {
            OpKind::Dispatched { request_id, silent, group_id } => {
                if !ok {
                    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok: false, result: val });
                    self.drop_group(group_id);
                } else if !silent {
                    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok: true, result: val });
                }
                !self.queue.is_empty()
            }
            OpKind::Probe { mut base, step } => {
                let (req_id, gid) = (base.call.request_id, base.call.group_id);
                match advance_probe(msg_id, ok, &val, &mut op.msg_ids, &mut base, step, &env) {
                    Ok(Ok(batch)) => {
                        self.pending_send = Some(batch);
                        true
                    }
                    Ok(Err(wait_step)) => {
                        op.kind = OpKind::Probe { base, step: wait_step };
                        self.active = Some(op);
                        false
                    }
                    Err(msg) => {
                        send_fail(tab_id, req_id, msg, out_tx);
                        self.drop_group(gid);
                        !self.queue.is_empty()
                    }
                }
            }
        }
    }
}

fn advance_probe(
    msg_id: i32,
    ok: bool,
    val: &Value,
    msg_ids: &mut Vec<i32>,
    base: &mut ProbeBase,
    step: ProbeStep,
    env: &TabEnv<'_>,
) -> Result<Result<QueuedBatch, ProbeStep>, &'static str> {
    let take_base = |b: &mut ProbeBase| ProbeBase {
        call: InputCall {
            request_id: b.call.request_id,
            method: std::mem::take(&mut b.call.method),
            params: b.call.params.take(),
            silent: b.call.silent,
            group_id: b.call.group_id,
        },
        start_excl_rev: b.start_excl_rev,
        rx: b.rx,
        ry: b.ry,
        scale1: b.scale1,
    };
    match step {
        ProbeStep::Metrics1 => {
            let vp1 = ok.then(|| ViewportMetrics::parse(val)).flatten().ok_or(CHANGED)?;
            let doc_x = (base.rx / base.scale1 + vp1.page_x).round() as i64;
            let doc_y = (base.ry / base.scale1 + vp1.page_y).round() as i64;
            Ok(Ok(QueuedBatch {
                messages: vec![env.hit_req(doc_x, doc_y)],
                kind: OpKind::Probe { base: take_base(base), step: ProbeStep::Hit1(HitTarget { vp1, doc_x, doc_y }) },
            }))
        }
        ProbeStep::Hit1(hit) => {
            if !ok {
                return Err(CHANGED);
            }
            let backend_id = val.get("backendNodeId").and_then(Value::as_i64).ok_or(CHANGED)?;
            let frame_id = val.get("frameId").and_then(Value::as_str).ok_or(CHANGED)?.to_owned();
            let (access, session, start_frame_rev, granted) = {
                let l = env.ledger.lock().unwrap();
                (l.access(&frame_id), l.session_for_frame(&frame_id), l.frame_chain_rev(&frame_id), env.has_inherited_grant(&l, Some(&frame_id)))
            };
            match access {
                Access::Frame if granted => return Err(INHERITED_PERMISSION_MSG),
                Access::Frame => {}
                Access::Extension => return Err(EXTENSION_FRAME),
                Access::Unavailable => return Err(UNAVAILABLE_FRAME),
            }
            let start_frame_rev = start_frame_rev.ok_or(UNAVAILABLE_FRAME)?;
            let msg = env.cdp_req("DOM.describeNode", json!({ "backendNodeId": backend_id }), session.as_deref());
            Ok(Ok(QueuedBatch {
                messages: vec![msg],
                kind: OpKind::Probe {
                    base: take_base(base),
                    step: ProbeStep::Describe { hit, frame: VerifiedFrame { start_frame_rev, backend_id, frame_id }, session },
                },
            }))
        }
        ProbeStep::Describe { hit, frame, .. } => {
            let name = val.get("node").and_then(|n| n.get("nodeName")).and_then(Value::as_str).unwrap_or("");
            if !ok || is_frame_owner(name) {
                return Err(CHANGED);
            }
            let m2 = env.cdp_req("Page.getLayoutMetrics", json!({}), None);
            let h2 = env.hit_req(hit.doc_x, hit.doc_y);
            let (metrics2_id, hit2_id) = (m2.0, h2.0);
            Ok(Ok(QueuedBatch {
                messages: vec![m2, h2],
                kind: OpKind::Probe {
                    base: take_base(base),
                    step: ProbeStep::Verify2 { vp1: hit.vp1, frame, metrics2_id, hit2_id, metrics2: None, hit2: None },
                },
            }))
        }
        ProbeStep::Verify2 { vp1, frame, metrics2_id, hit2_id, mut metrics2, mut hit2 } => {
            if msg_id == metrics2_id {
                metrics2 = Some(ok.then(|| ViewportMetrics::parse(val)).flatten().ok_or(()));
            } else if msg_id == hit2_id {
                let parsed = ok.then(|| Some((val.get("backendNodeId")?.as_i64()?, val.get("frameId")?.as_str()?.to_owned()))).flatten();
                hit2 = Some(parsed.ok_or(()));
            }
            let (m2, h2) = match (metrics2, hit2) {
                (Some(m2), Some(h2)) => (m2, h2),
                (metrics2, hit2) => {
                    msg_ids.retain(|&id| id != msg_id);
                    return Ok(Err(ProbeStep::Verify2 { vp1, frame, metrics2_id, hit2_id, metrics2, hit2 }));
                }
            };
            if env.prompts.is_covered() {
                return Err(COVERED);
            }
            let is_wheel = base.call.method == "Input.dispatchMouseEvent"
                && base.call.params.get("type").and_then(Value::as_str) == Some("mouseWheel");
            let scale2 = read_emulation_scale(env.emulation_scale);
            let scroll_ok = (is_wheel || m2.is_ok_and(|vp2| vp1.matches(vp2))) && (scale2 - base.scale1).abs() < 1e-4;
            let hit2_ok = if is_wheel {
                // Smooth-scroll wheel bursts move elements and `page_y` between probes; still
                // require the second hit to stay inside the same verified non-extension frame.
                h2.is_ok_and(|(_, f2)| f2 == frame.frame_id)
            } else {
                h2.is_ok_and(|(b2, f2)| b2 == frame.backend_id && f2 == frame.frame_id)
            };
            let (ledger_ok, granted) = {
                let l = env.ledger.lock().unwrap();
                let ok = !l.is_unprepared()
                    && l.exclusion_revision == base.start_excl_rev
                    && l.frame_chain_rev(&frame.frame_id) == Some(frame.start_frame_rev)
                    && l.access(&frame.frame_id) == Access::Frame
                    && l.main_frame_input_ok();
                (ok, env.has_inherited_grant(&l, Some(&frame.frame_id)))
            };
            if granted {
                return Err(INHERITED_PERMISSION_MSG);
            }
            let surface_ok = classify_surface(env.browser, env.is_popup, env.snap, env.prompts, env.ledger) != Surface::WholeTab;
            if !scroll_ok || !hit2_ok || !ledger_ok || !surface_ok || !env.main_input_ok() {
                return Err(CHANGED);
            }
            set_rounded_coords(&mut base.call.params, base.rx, base.ry);
            env.prompts.agent_input();
            Ok(Ok(env.dispatch_batch(&mut base.call)))
        }
    }
}

/// Flushes a queued probe/dispatch batch, enforces probe timeout, or starts the next queued
/// `Input.*` call outside any CEF DevTools observer callback.
#[allow(clippy::too_many_arguments)]
pub(crate) fn pump(
    tab_id: u64,
    guard: &Mutex<InputGuard>,
    browser: &Browser,
    host: &BrowserHost,
    is_popup: bool,
    isolated: bool,
    is_preview: bool,
    snap: &Mutex<TabSnapshot>,
    prompts: &TabPrompts,
    permissions: &PermissionTracker,
    ledger: &Mutex<EngineCdpLedger>,
    emulation_scale: &AtomicU32,
    cdp_id_map: &Mutex<HashMap<i32, CdpPending>>,
    next_cdp_id: &AtomicI32,
    out_tx: &Output,
) {
    let env = TabEnv { browser: Some(browser), is_popup, isolated, is_preview, snap, prompts, permissions, ledger, emulation_scale, next_cdp_id };
    loop {
        let next = {
            let mut g = guard.lock().unwrap();
            if let Some(ref op) = g.active
                && op.kind.is_probe()
                && op.started_at.elapsed() >= PROBE_TIMEOUT
            {
                let timed_out = g.active.take().unwrap();
                let (req_id, gid) = (timed_out.kind.request_id(), timed_out.kind.group_id());
                g.drop_group(gid);
                drop(g);
                {
                    let mut map = cdp_id_map.lock().unwrap();
                    for mid in timed_out.msg_ids {
                        map.remove(&mid);
                    }
                }
                send_fail(tab_id, req_id, CHANGED, out_tx);
                continue;
            }
            if let Some(batch) = g.pending_send.take() {
                g.activate(batch)
            } else if g.active.is_some() {
                return;
            } else {
                let Some(mut call) = g.queue.pop_front() else { return };
                match prepare_call(&mut call, browser, &env) {
                    Ok(batch) => g.activate(batch),
                    Err(msg) => {
                        let (req_id, gid) = (call.request_id, call.group_id);
                        g.drop_group(gid);
                        drop(g);
                        send_fail(tab_id, req_id, msg, out_tx);
                        continue;
                    }
                }
            }
        };
        let (request_id, group_id, messages) = next;
        {
            let mut map = cdp_id_map.lock().unwrap();
            for (mid, _) in &messages {
                map.insert(*mid, CdpPending::InputGuard);
            }
        }
        if messages.iter().any(|(_, raw)| host.send_dev_tools_message(Some(raw.as_bytes())) != 1) {
            {
                let mut map = cdp_id_map.lock().unwrap();
                for (mid, _) in &messages {
                    map.remove(mid);
                }
            }
            {
                let mut g = guard.lock().unwrap();
                g.active = None;
                g.drop_group(group_id);
            }
            send_fail(tab_id, request_id, "send_dev_tools_message rejected", out_tx);
            continue;
        }
        return;
    }
}

fn prepare_call(call: &mut InputCall, browser: &Browser, env: &TabEnv<'_>) -> Result<QueuedBatch, &'static str> {
    if env.prompts.is_covered() {
        return Err(COVERED);
    }
    if classify_surface(Some(browser), env.is_popup, env.snap, env.prompts, env.ledger) == Surface::WholeTab {
        return Err(WHOLE_TAB);
    }
    let (unprepared, start_excl_rev, whole_tab_granted) = {
        let l = env.ledger.lock().unwrap();
        (l.is_unprepared(), l.exclusion_revision, env.has_inherited_grant(&l, None))
    };
    if whole_tab_granted {
        return Err(INHERITED_PERMISSION_MSG);
    }
    if unprepared {
        return Err(UNPREPARED);
    }
    if !env.main_input_ok() {
        return Err(CHANGED);
    }
    match call.method.as_str() {
        "Input.dispatchMouseEvent" | "Input.dispatchDragEvent" => {
            let x = call.params.get("x").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or(CHANGED)?;
            let y = call.params.get("y").and_then(Value::as_f64).filter(|v| v.is_finite()).ok_or(CHANGED)?;
            let (rx, ry, scale1) = (x.round(), y.round(), read_emulation_scale(env.emulation_scale));
            let owned = InputCall {
                request_id: call.request_id,
                method: std::mem::take(&mut call.method),
                params: call.params.take(),
                silent: call.silent,
                group_id: call.group_id,
            };
            Ok(QueuedBatch {
                messages: vec![env.cdp_req("Page.getLayoutMetrics", json!({}), None)],
                kind: OpKind::Probe { base: ProbeBase { call: owned, start_excl_rev, rx, ry, scale1 }, step: ProbeStep::Metrics1 },
            })
        }
        "Input.dispatchKeyEvent" | "Input.insertText" => {
            check_focused_frame(browser, env.ledger, env.prompts)?;
            env.prompts.agent_input();
            Ok(env.dispatch_batch(call))
        }
        "Input.setInterceptDrags" => Ok(env.dispatch_batch(call)),
        _ => Err(UNSUPPORTED_INPUT),
    }
}

fn read_emulation_scale(scale: &AtomicU32) -> f64 {
    let s = f64::from(f32::from_bits(scale.load(Ordering::Acquire)));
    if s.is_finite() && (0.25..=4.0).contains(&s) { s } else { 1.0 }
}

/// Returns `true` for URLs whose security origin is inherited from a creator/parent rather than
/// carried in the URL string itself (including query/fragment forms like `about:blank#x` or
/// `about:srcdoc?q`, plus `javascript:`, `data:`, and `blob:null/`; READER-12 Round-2 Blocker #2).
fn is_ambiguous_focused_url(url: &str) -> bool {
    let t = url.trim();
    if t.is_empty() {
        return true;
    }
    let lower = t.to_ascii_lowercase();
    for prefix in ["about:blank", "about:srcdoc"] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with('?') || rest.starts_with('#'))
        {
            return true;
        }
    }
    lower.starts_with("javascript:") || lower.starts_with("data:") || lower.starts_with("blob:null/")
}

/// Walks `browser.focused_frame()` through `frame.parent()` to `browser.main_frame()`, checking
/// every ancestor's `url()` with `input_document` AND consulting `EngineCdpLedger`/`TabPrompts` so
/// `about:blank`/`about:srcdoc` (including `?`/`#`) frames that inherited a `chrome-extension://`
/// origin fail closed (`chromium.ts:1121-1124, 2552`; READER-12 #444 Blocker #4 & Round-2 #2).
fn check_focused_frame(browser: &Browser, ledger: &Mutex<EngineCdpLedger>, prompts: &TabPrompts) -> Result<(), &'static str> {
    let Some(main) = browser.main_frame() else { return Err(CHANGED) };
    let main_id = CefString::from(&main.identifier()).to_string();
    let Some(mut cur) = browser.focused_frame() else { return Err(CHANGED) };
    let has_excluded = ledger.lock().unwrap().has_excluded();
    let has_ext_risk = has_excluded || prompts.has_any_pending_ext_subframe();
    for _ in 0..MAX_FRAME_DEPTH {
        if cur.is_valid() != 1 {
            return Err(CHANGED);
        }
        let url = CefString::from(&cur.url()).to_string();
        if !input_document(&url, "") || (is_ambiguous_focused_url(&url) && has_ext_risk) {
            return Err(CHANGED);
        }
        match cur.parent() {
            Some(parent) => cur = parent,
            None => return (CefString::from(&cur.identifier()).to_string() == main_id).then_some(()).ok_or(CHANGED),
        }
    }
    Err(CHANGED)
}

fn is_frame_owner(name: &str) -> bool {
    ["iframe", "frame", "object", "embed", "fencedframe", "portal"].iter().any(|tag| name.eq_ignore_ascii_case(tag))
}

fn set_rounded_coords(params: &mut Value, rx: f64, ry: f64) {
    if let Some(obj) = params.as_object_mut() {
        obj.insert("x".into(), json!(rx));
        obj.insert("y".into(), json!(ry));
    }
}
