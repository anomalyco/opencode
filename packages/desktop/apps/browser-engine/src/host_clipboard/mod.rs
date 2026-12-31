//! Native CEF renderer V8 bridge for `navigator.clipboard.writeText()` on Wayland hosts running
//! X11 Ozone CEF (`#70903`).
//!
//! Ordinary human tabs stay free of CDP (`Runtime.enable` / `Page.enable` / `Target.setAutoAttach`
//! / `Runtime.addBinding`) to avoid Turnstile `600010` regressions (`#2430`). When the host runs
//! on Wayland while CEF uses X11 Ozone (`linux_gpu::uses_host_clipboard()`), Chromium's built-in
//! `writeText()` writes to XWayland's isolated clipboard rather than the host Wayland clipboard.
//! This module wraps `Clipboard.prototype.writeText` after Blink installs conditional features with zero
//! `globalThis` globals, sends the bounded UTF-8 payload to the browser process via
//! `CefProcessMessage`, enforces the same security invariants as
//! `TabCdpObserver::answer_clipboard_ask` plus CSP sandbox verification, forwards the text as
//! `EngineMsg::CopiedText`, and settles the originating page `Promise`.

use std::sync::Mutex;
use std::sync::atomic::{AtomicU64, Ordering};

use cef::{
    Browser, CefString, CefStringUserfree, Frame, ImplBinaryValue, ImplBrowser, ImplBrowserHost,
    ImplFrame, ImplListValue, ImplProcessMessage, ListValue, ProcessId, ProcessMessage, ValueType,
};

use crate::selection::MAX_COPIED_TEXT_BYTES;
use crate::tab_client::TabNativeBridge;
use crate::wire::EngineMsg;

pub(crate) const EXTRA_INFO_HOST_CLIPBOARD: &str = "opencode.host_clipboard";
const MSG_CLIPBOARD_WRITE_TEXT: &str = "opencode.clipboard_write_text";
const MSG_CLIPBOARD_WRITE_TEXT_RESULT: &str = "opencode.clipboard_write_text_result";
const MAX_FRAME_ANCESTOR_DEPTH: usize = 64;
const MAX_PENDING_WRITES: usize = 64;

static NEXT_WRITE_TOKEN: AtomicU64 = AtomicU64::new(1);

fn next_write_token() -> u64 {
    loop {
        let token = NEXT_WRITE_TOKEN.fetch_add(1, Ordering::Relaxed);
        if token != 0 {
            return token;
        }
    }
}

enum PendingClipboardReply {
    Native { frame_id: String, ctx_gen: i32, req_id: i32 },
    Cdp { allow_msg: String, deny_msg: String },
}

struct PendingClipboardWrite {
    token: u64,
    reply: PendingClipboardReply,
}

#[derive(Default)]
pub(crate) struct TabHostClipboardState {
    pending: Vec<PendingClipboardWrite>,
}

fn send_write_text_result(frame: &Frame, ctx_gen: i32, req_id: i32, allowed: bool) {
    if frame.is_valid() == 0 { return; }
    let Some(mut reply) = cef::process_message_create(Some(&CefString::from(MSG_CLIPBOARD_WRITE_TEXT_RESULT))) else { return };
    if let Some(list) = reply.argument_list() {
        list.set_int(0, ctx_gen);
        list.set_int(1, req_id);
        list.set_bool(2, i32::from(allowed));
        frame.send_process_message(ProcessId::RENDERER, Some(&mut reply));
    }
}

fn frame_same_origin_unsandboxed(
    browser: Option<&Browser>,
    frame: &Frame,
    notification_gate: &crate::notification_gate::TabNotificationGate,
) -> bool {
    let Some(browser) = browser else { return false };
    let Some(main_frame) = browser.main_frame() else { return false };
    if main_frame.is_valid() == 0 {
        return false;
    }
    let main_fid = CefString::from(&main_frame.identifier()).to_string();
    if main_fid.is_empty() {
        return false;
    }
    let main_url = CefString::from(&main_frame.url()).to_string();
    let Some(main_origin) = browser_policy::destination_origin(&main_url)
        .filter(|o| crate::prompts::is_secure_origin(o))
    else {
        return false;
    };
    if notification_gate.is_known_sandboxed(&main_fid) {
        return false;
    }
    let check_frame = |f: &Frame| -> Option<bool> {
        if f.is_valid() == 0 {
            return Some(false);
        }
        if CefString::from(&f.identifier()).to_string() == main_fid {
            return Some(true);
        }
        let url = CefString::from(&f.url()).to_string();
        match browser_policy::destination_origin(&url) {
            Some(origin) if origin != main_origin => Some(false),
            Some(_) => None,
            None => {
                let lower = url.trim().to_ascii_lowercase();
                (lower != "about:blank" && lower != "about:srcdoc").then_some(false)
            }
        }
    };
    if let Some(done) = check_frame(frame) {
        return done;
    }
    let mut cur = frame.parent();
    for _ in 1..MAX_FRAME_ANCESTOR_DEPTH {
        let Some(f) = cur else { return false };
        if let Some(done) = check_frame(&f) {
            return done;
        }
        cur = f.parent();
    }
    false
}

fn read_bounded_clipboard_utf8(list: &ListValue, idx: usize) -> Option<String> {
    if idx >= list.size() {
        return None;
    }
    match list.get_type(idx) {
        ValueType::NULL => Some(String::new()),
        ValueType::BINARY => {
            let bin = list.binary(idx)?;
            let size = bin.size();
            if size == 0 {
                return Some(String::new());
            }
            if size > MAX_COPIED_TEXT_BYTES {
                return None;
            }
            let mut buf = vec![0u8; size];
            let read = bin.data(Some(&mut buf), 0);
            buf.truncate(read.min(size));
            let mut text = String::from_utf8(buf).ok()?;
            let bounded_len =
                crate::selection::truncate_utf8_prefix(&text, MAX_COPIED_TEXT_BYTES).len();
            text.truncate(bounded_len);
            Some(text)
        }
        _ => None,
    }
}

/// Authoritative browser-process verdict for native renderer `navigator.clipboard.writeText()`.
pub(crate) fn handle_browser_msg(
    browser: Option<&Browser>,
    frame: &Frame,
    msg_name: &CefStringUserfree,
    msg: &ProcessMessage,
    prompts: &crate::prompts::TabPrompts,
    bridge: &TabNativeBridge,
) -> bool {
    if !crate::notification_gate::cef_string_eq_ascii(msg_name, MSG_CLIPBOARD_WRITE_TEXT) {
        return false;
    }
    let Some(args) = msg.argument_list() else { return true };
    if args.size() < 3
        || args.get_type(0) != ValueType::INT
        || args.get_type(1) != ValueType::INT
    {
        return true;
    }
    let ctx_gen = args.int(0);
    let req_id = args.int(1);
    if ctx_gen <= 0 || req_id <= 0 {
        return true;
    }
    if !bridge.host_clipboard
        || bridge.is_preview
        || prompts.agent_driven.load(Ordering::Acquire)
        || !bridge.context_ready.load(Ordering::Acquire)
        || !bridge.clipboard_gate.is_focused()
        || frame.is_valid() == 0
        || !frame_same_origin_unsandboxed(browser, frame, &bridge.notification_gate)
    {
        send_write_text_result(frame, ctx_gen, req_id, false);
        return true;
    }
    let Some(text) = read_bounded_clipboard_utf8(&args, 2) else {
        send_write_text_result(frame, ctx_gen, req_id, false);
        return true;
    };
    let frame_id = CefString::from(&frame.identifier()).to_string();
    if frame_id.is_empty() {
        send_write_text_result(frame, ctx_gen, req_id, false);
        return true;
    }
    let (token, evicted) = enqueue_pending(
        &bridge.host_clipboard_writes,
        PendingClipboardReply::Native { frame_id, ctx_gen, req_id },
    );
    if let Some(ev) = evicted
        && let Some(b) = browser
    {
        settle_pending_write(b, ev.reply, false);
    }
    if bridge
        .out_tx
        .send(EngineMsg::CopiedText {
            tab_id: bridge.tab_id,
            text,
            cut_token: None,
            write_token: Some(token),
        })
        .is_err()
    {
        bridge.host_clipboard_writes.lock().unwrap().pending.retain(|p| p.token != token);
        send_write_text_result(frame, ctx_gen, req_id, false);
    }
    true
}

fn enqueue_pending(
    state: &Mutex<TabHostClipboardState>,
    reply: PendingClipboardReply,
) -> (u64, Option<PendingClipboardWrite>) {
    let token = next_write_token();
    let mut st = state.lock().unwrap();
    let evicted = (st.pending.len() >= MAX_PENDING_WRITES).then(|| st.pending.remove(0));
    st.pending.push(PendingClipboardWrite { token, reply });
    (token, evicted)
}

fn settle_pending_write(browser: &Browser, reply: PendingClipboardReply, ok: bool) {
    match reply {
        PendingClipboardReply::Native { frame_id, ctx_gen, req_id } => {
            if let Some(frame) =
                browser.frame_by_identifier(Some(&CefString::from(frame_id.as_str())))
            {
                send_write_text_result(&frame, ctx_gen, req_id, ok);
            }
        }
        PendingClipboardReply::Cdp { allow_msg, deny_msg } => {
            if let Some(host) = browser.host() {
                let raw = if ok { allow_msg } else { deny_msg };
                let _ = host.send_dev_tools_message(Some(raw.as_bytes()));
            }
        }
    }
}

/// Queues a CDP `bridgeWriteText()` host write and returns any CDP deny replies for `outbox`
/// (evicted prior CDP write and/or send failure) without re-entering `send_dev_tools_message`.
pub(crate) fn queue_cdp_write(
    tab_id: u64,
    browser: Option<&Browser>,
    state: &Mutex<TabHostClipboardState>,
    out_tx: &crate::output::Output,
    text: String,
    allow_msg: String,
    deny_msg: String,
) -> Vec<String> {
    let mut cdp_replies = Vec::new();
    let (token, evicted) =
        enqueue_pending(state, PendingClipboardReply::Cdp { allow_msg, deny_msg: deny_msg.clone() });
    if let Some(ev) = evicted {
        match ev.reply {
            PendingClipboardReply::Cdp { deny_msg: ev_deny, .. } => cdp_replies.push(ev_deny),
            reply @ PendingClipboardReply::Native { .. } => {
                if let Some(b) = browser { settle_pending_write(b, reply, false); }
            }
        }
    }
    if out_tx
        .send(EngineMsg::CopiedText { tab_id, text, cut_token: None, write_token: Some(token) })
        .is_err()
    {
        state.lock().unwrap().pending.retain(|p| p.token != token);
        cdp_replies.push(deny_msg);
    }
    cdp_replies
}

/// Settles the originating renderer or CDP `writeText()` `Promise` once the host reports whether
/// writing to the OS clipboard succeeded.
pub(crate) fn confirm_write(
    browser: &Browser,
    state: &Mutex<TabHostClipboardState>,
    token: u64,
    ok: bool,
) {
    let entry = {
        let mut st = state.lock().unwrap();
        st.pending.iter().position(|p| p.token == token).map(|idx| st.pending.remove(idx))
    };
    if let Some(entry) = entry {
        settle_pending_write(browser, entry.reply, ok);
    }
}

/// Rejects every in-flight native or CDP `writeText()` `Promise` on `browser` (host disconnect
/// or tab close).
pub(crate) fn fail_all_pending(browser: &Browser, state: &Mutex<TabHostClipboardState>) {
    let drained: Vec<_> = state.lock().unwrap().pending.drain(..).collect();
    for entry in drained {
        settle_pending_write(browser, entry.reply, false);
    }
}

#[cfg(target_os = "linux")]
mod renderer;

#[cfg(not(target_os = "linux"))]
mod renderer {
    use cef::{Browser, CefStringUserfree, DictionaryValue, Frame, ProcessMessage, V8Context};

    #[cfg(not(windows))]
    pub(crate) fn is_enabled(_: i32) -> bool {
        false
    }
    pub(crate) fn on_browser_created(_: Option<&Browser>, _: Option<&DictionaryValue>) {}
    pub(crate) fn on_browser_destroyed(_: i32) {}
    #[cfg(not(windows))]
    pub(crate) fn install(_: &Browser, _: &Frame, _: &V8Context) {}
    pub(crate) fn on_context_released(_: &V8Context) {}
    pub(crate) fn handle_renderer_msg(
        _: Option<&Frame>,
        _: &CefStringUserfree,
        _: &ProcessMessage,
    ) -> bool {
        false
    }
}

#[cfg(not(windows))]
pub(crate) use renderer::{install, is_enabled};
pub(crate) use renderer::{
    handle_renderer_msg, on_browser_created, on_browser_destroyed, on_context_released,
};
