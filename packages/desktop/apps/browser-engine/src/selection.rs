//! Native CEF renderer-DOM selection copy/cut without CDP (`#4091`).
//!
//! Tracks the browser's live selection text, sequence number, and password/`-webkit-text-security`
//! redaction via `RenderHandler::on_text_selection_changed`, and performs browser-authenticated
//! host-bridged copy/cut through a targeted `CefProcessMessage` + `CefDOMVisitor` round-trip.

use std::sync::Mutex;

use cef::rc::Rc as _;
use cef::{
    CefString, CefStringUserfree, DomFormControlType, Domdocument, Domnode, Domvisitor, Frame,
    ImplBinaryValue, ImplBrowser, ImplDomdocument, ImplDomnode, ImplDomvisitor, ImplFrame,
    ImplListValue, ImplProcessMessage, ProcessId, ProcessMessage, ValueType, WrapDomvisitor,
    wrap_domvisitor,
};
use serde_json::json;

use crate::engine::ManagedTab;
use crate::output::Output;
use crate::tab_client::TabNativeBridge;
use crate::wire::{EngineMsg, TabSnapshot};

pub(crate) const MAX_COPIED_TEXT_BYTES: usize = 4 * 1024 * 1024;

const MSG_COPY_SELECTION: &str = "opencode.copy_selection";
const MSG_COPY_SELECTION_RESULT: &str = "opencode.copy_selection_result";
const MAX_DOM_ANCESTOR_DEPTH: usize = 64;
const MAX_REQUEST_ID_CHARS: usize = 20;

#[derive(Clone)]
pub(crate) struct PendingCopyRequest {
    pub request_id: u64,
    pub cut: bool,
    pub frame_id: String,
    pub selection_seq: u64,
}

#[derive(Clone)]
pub(crate) struct PendingCut {
    pub token: u64,
    pub frame_id: String,
    pub selection_seq: u64,
}

#[derive(Default)]
pub(crate) struct TabSelectionState {
    pub text: String,
    pub redacted: bool,
    pub seq: u64,
    pub next_request_id: u64,
    pub pending: Option<PendingCopyRequest>,
    pub next_cut_token: u64,
    pub pending_cut: Option<PendingCut>,
}

pub(crate) fn truncate_utf8_prefix(s: &str, max_bytes: usize) -> &str {
    if s.len() <= max_bytes {
        return s;
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

fn emit_copy_diagnostic(tab_id: u64, snap: &Mutex<TabSnapshot>, cause: &'static str, cut: bool, out_tx: &Output) {
    let url = snap.lock().unwrap().url.clone();
    let origin = crate::diagnostics::log_origin(&url);
    let _ = out_tx.send(EngineMsg::PageDiagnostic {
        tab_id,
        level: "warn".into(),
        event: "browser copy selection diagnostic".into(),
        fields: json!({
            "cause": cause,
            "cut": cut,
            "origin": origin,
        }),
    });
}

fn has_attr(node: &Domnode, attr: &str) -> bool {
    node.is_element() != 0 && node.has_element_attribute(Some(&CefString::from(attr))) != 0
}

fn in_disabled_fieldset(node: &Domnode) -> bool {
    let mut cur = node.parent();
    for _ in 0..MAX_DOM_ANCESTOR_DEPTH {
        let Some(el) = cur else { break };
        if el.is_element() != 0 {
            let tag = CefString::from(&el.element_tag_name()).to_string();
            if tag.eq_ignore_ascii_case("fieldset") && has_attr(&el, "disabled") {
                return true;
            }
        }
        cur = el.parent();
    }
    false
}

fn is_contenteditable_tree(node: &Domnode) -> bool {
    let mut cur = Some(node.clone());
    for _ in 0..MAX_DOM_ANCESTOR_DEPTH {
        let Some(el) = cur else { break };
        if el.is_element() != 0 && has_attr(&el, "contenteditable") {
            let raw = CefString::from(&el.element_attribute(Some(&CefString::from("contenteditable"))))
                .to_string();
            let val = raw.trim();
            if val.is_empty()
                || val.eq_ignore_ascii_case("true")
                || val.eq_ignore_ascii_case("plaintext-only")
            {
                return true;
            }
            if val.eq_ignore_ascii_case("false") {
                return false;
            }
        }
        cur = el.parent();
    }
    false
}

fn can_cut_document(doc: &Domdocument, focused: Option<&Domnode>) -> bool {
    let Some(node) = focused else {
        return doc.body().is_some_and(|b| b.is_editable() != 0);
    };
    if node.is_form_control_element() != 0 {
        return node.is_editable() != 0
            && !has_attr(node, "readonly")
            && !has_attr(node, "disabled")
            && !in_disabled_fieldset(node);
    }
    node.is_editable() != 0
        && (is_contenteditable_tree(node) || doc.body().is_some_and(|b| b.is_editable() != 0))
}

fn send_copy_selection_result(
    frame: &Frame,
    request_id: &str,
    is_password: bool,
    can_cut: bool,
    truncated: bool,
    bytes: Option<&[u8]>,
) {
    let Some(mut msg) = cef::process_message_create(Some(&CefString::from(MSG_COPY_SELECTION_RESULT)))
    else {
        return;
    };
    let Some(args) = msg.argument_list() else {
        return;
    };
    args.set_string(0, Some(&CefString::from(request_id)));
    args.set_bool(1, i32::from(is_password));
    args.set_bool(2, i32::from(can_cut));
    args.set_bool(3, i32::from(truncated));
    if let Some(data) = bytes.filter(|b| !b.is_empty())
        && let Some(mut bin) = cef::binary_value_create(Some(data))
    {
        args.set_binary(4, Some(&mut bin));
    } else {
        args.set_null(4);
    }
    frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
}

wrap_domvisitor! {
    struct CopySelectionVisitor {
        frame: Frame,
        request_id: String,
    }

    impl Domvisitor {
        fn visit(&self, document: Option<&mut Domdocument>) {
            let Some(doc) = document else {
                send_copy_selection_result(&self.frame, &self.request_id, false, false, false, None);
                return;
            };
            let focused = doc.focused_node();
            let is_password = focused.as_ref().is_some_and(|n| {
                n.is_form_control_element() != 0
                    && n.form_control_element_type() == DomFormControlType::INPUT_PASSWORD
            });
            if is_password {
                send_copy_selection_result(&self.frame, &self.request_id, true, false, false, None);
                return;
            }
            let can_cut = can_cut_document(doc, focused.as_ref());
            let raw = if doc.has_selection() != 0 {
                CefString::from(&doc.selection_as_text()).to_string()
            } else {
                String::new()
            };
            let truncated = raw.len() > MAX_COPIED_TEXT_BYTES;
            let bounded = truncate_utf8_prefix(&raw, MAX_COPIED_TEXT_BYTES);
            let bytes = (!bounded.is_empty()).then_some(bounded.as_bytes());
            send_copy_selection_result(&self.frame, &self.request_id, false, can_cut, truncated, bytes);
        }
    }
}

pub(crate) fn start_copy_selection(tab_id: u64, t: &ManagedTab, cut: bool, out_tx: &Output) {
    let frame = t
        .browser
        .focused_frame()
        .or_else(|| t.browser.main_frame())
        .filter(|f| f.is_valid() != 0);
    if let Some(frame) = frame {
        let frame_id = CefString::from(&frame.identifier()).to_string();
        if !frame_id.is_empty()
            && let Some(mut msg) = cef::process_message_create(Some(&CefString::from(MSG_COPY_SELECTION)))
            && let Some(args) = msg.argument_list()
        {
            let (request_id, superseded) = {
                let mut state = t.selection.lock().unwrap();
                let id = state.next_request_id.wrapping_add(1);
                state.next_request_id = id;
                let selection_seq = state.seq;
                let prev = state.pending.replace(PendingCopyRequest {
                    request_id: id,
                    cut,
                    frame_id,
                    selection_seq,
                });
                (id, prev.is_some())
            };
            if superseded {
                emit_copy_diagnostic(tab_id, &t.snap, "superseded-request", cut, out_tx);
            }
            let id_str = request_id.to_string();
            args.set_string(0, Some(&CefString::from(id_str.as_str())));
            frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
            return;
        }
    }
    let (cached_text, redacted) = {
        let state = t.selection.lock().unwrap();
        (state.text.clone(), state.redacted)
    };
    if !cut && !redacted && !cached_text.is_empty() {
        if out_tx
            .send(EngineMsg::CopiedText { tab_id, text: cached_text, cut_token: None, write_token: None })
            .is_err()
        {
            emit_copy_diagnostic(tab_id, &t.snap, "host-send-failed", cut, out_tx);
        }
    } else {
        let cause = if redacted { "redacted-fallback" } else { "no-live-frame" };
        emit_copy_diagnostic(tab_id, &t.snap, cause, cut, out_tx);
    }
}

pub(crate) fn handle_renderer_msg(
    frame: Option<&Frame>,
    name: &CefStringUserfree,
    msg: Option<&mut ProcessMessage>,
) -> bool {
    if !crate::notification_gate::cef_string_eq_ascii(name, MSG_COPY_SELECTION) {
        return false;
    }
    let Some(frame) = frame else {
        return true;
    };
    let Some(request_id) = msg.and_then(|m| m.argument_list()).and_then(|args| {
        if args.size() == 0 || args.get_type(0) != ValueType::STRING {
            return None;
        }
        let raw = args.string(0);
        let id = crate::notification_gate::decode_bounded_cef_string(&raw, MAX_REQUEST_ID_CHARS);
        (!id.is_empty()).then_some(id)
    }) else {
        return true;
    };
    let mut visitor = CopySelectionVisitor::new(frame.clone(), request_id);
    frame.visit_dom(Some(&mut visitor));
    true
}

pub(crate) fn handle_browser_reply(
    frame: Option<&Frame>,
    name: &CefStringUserfree,
    msg: Option<&mut ProcessMessage>,
    bridge: &TabNativeBridge,
) -> bool {
    if !crate::notification_gate::cef_string_eq_ascii(name, MSG_COPY_SELECTION_RESULT) {
        return false;
    }
    let Some(frame) = frame else {
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "reply-missing-frame", false, &bridge.out_tx);
        return true;
    };
    let Some(args) = msg.and_then(|m| m.argument_list()) else {
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "malformed-reply-args", false, &bridge.out_tx);
        return true;
    };
    if args.size() < 5
        || args.get_type(0) != ValueType::STRING
        || args.get_type(1) != ValueType::BOOL
        || args.get_type(2) != ValueType::BOOL
        || args.get_type(3) != ValueType::BOOL
    {
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "malformed-reply-args", false, &bridge.out_tx);
        return true;
    }
    let raw_id = args.string(0);
    let id_str = crate::notification_gate::decode_bounded_cef_string(&raw_id, MAX_REQUEST_ID_CHARS);
    let Ok(request_id) = id_str.parse::<u64>() else {
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "malformed-reply-id", false, &bridge.out_tx);
        return true;
    };
    let is_password = args.bool(1) != 0;
    let can_cut = args.bool(2) != 0;
    let truncated = args.bool(3) != 0;
    let frame_id = CefString::from(&frame.identifier()).to_string();
    let matched = {
        let mut state = bridge.selection.lock().unwrap();
        let is_match = state
            .pending
            .as_ref()
            .is_some_and(|p| p.request_id == request_id && p.frame_id == frame_id);
        if is_match {
            let pending = state.pending.take();
            let cached_text = state.text.clone();
            let redacted = state.redacted;
            let current_seq = state.seq;
            pending.map(|p| (p, cached_text, redacted, current_seq))
        } else {
            None
        }
    };
    let Some((pending, cached_text, redacted, current_seq)) = matched else {
        emit_copy_diagnostic(
            bridge.tab_id,
            &bridge.snap,
            "unsolicited-or-mismatched-reply",
            false,
            &bridge.out_tx,
        );
        return true;
    };
    let cut = pending.cut;
    let dom_text = match args.get_type(4) {
        ValueType::NULL => String::new(),
        ValueType::BINARY => {
            let Some(bin) = args.binary(4) else {
                emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "malformed-reply-binary", cut, &bridge.out_tx);
                return true;
            };
            let size = bin.size();
            if size == 0 {
                String::new()
            } else if size > MAX_COPIED_TEXT_BYTES {
                emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "oversized-reply-binary", cut, &bridge.out_tx);
                return true;
            } else {
                let mut buf = vec![0u8; size];
                let read = bin.data(Some(&mut buf), 0);
                buf.truncate(read.min(size));
                match String::from_utf8(buf) {
                    Ok(s) => s,
                    Err(_) => {
                        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "invalid-reply-utf8", cut, &bridge.out_tx);
                        return true;
                    }
                }
            }
        }
        _ => {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "malformed-reply-binary", cut, &bridge.out_tx);
            return true;
        }
    };
    if is_password {
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "password-blocked", cut, &bridge.out_tx);
        return true;
    }
    if cut {
        if dom_text.is_empty() {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "empty-cut-selection", true, &bridge.out_tx);
            return true;
        }
        if truncated {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "cut-truncated-refused", true, &bridge.out_tx);
            return true;
        }
        if !can_cut {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "cut-not-editable", true, &bridge.out_tx);
            return true;
        }
        if current_seq != pending.selection_seq {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "cut-selection-stale", true, &bridge.out_tx);
            return true;
        }
        if frame.is_valid() == 0 {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "cut-frame-invalid", true, &bridge.out_tx);
            return true;
        }
        let token = {
            let mut state = bridge.selection.lock().unwrap();
            let next = state.next_cut_token.wrapping_add(1);
            let tok = if next == 0 { 1 } else { next };
            state.next_cut_token = tok;
            state.pending_cut = Some(PendingCut {
                token: tok,
                frame_id: pending.frame_id,
                selection_seq: current_seq,
            });
            tok
        };
        if bridge
            .out_tx
            .send(EngineMsg::CopiedText {
                tab_id: bridge.tab_id,
                text: dom_text,
                cut_token: Some(token),
                write_token: None,
            })
            .is_err()
        {
            {
                let mut state = bridge.selection.lock().unwrap();
                if state.pending_cut.as_ref().is_some_and(|p| p.token == token) {
                    state.pending_cut = None;
                }
            }
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "host-send-failed", true, &bridge.out_tx);
        }
        return true;
    }
    if !dom_text.is_empty() {
        if truncated {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "copy-truncated", false, &bridge.out_tx);
        }
        if bridge
            .out_tx
            .send(EngineMsg::CopiedText { tab_id: bridge.tab_id, text: dom_text, cut_token: None, write_token: None })
            .is_err()
        {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "host-send-failed", false, &bridge.out_tx);
        }
    } else if !redacted && !cached_text.is_empty() {
        if bridge
            .out_tx
            .send(EngineMsg::CopiedText {
                tab_id: bridge.tab_id,
                text: cached_text,
                cut_token: None,
                write_token: None,
            })
            .is_err()
        {
            emit_copy_diagnostic(bridge.tab_id, &bridge.snap, "host-send-failed", false, &bridge.out_tx);
        }
    } else {
        let cause = if redacted { "redacted-fallback" } else { "empty-selection" };
        emit_copy_diagnostic(bridge.tab_id, &bridge.snap, cause, false, &bridge.out_tx);
    }
    true
}

pub(crate) fn confirm_cut(tab_id: u64, t: &ManagedTab, token: u64, out_tx: &Output) {
    let confirmed = {
        let mut state = t.selection.lock().unwrap();
        let current_seq = state.seq;
        let matches = state
            .pending_cut
            .as_ref()
            .is_some_and(|p| p.token == token && p.selection_seq == current_seq);
        if matches {
            state.pending_cut.take()
        } else {
            if state.pending_cut.as_ref().is_some_and(|p| p.token == token) {
                state.pending_cut = None;
            }
            None
        }
    };
    let Some(pending_cut) = confirmed else {
        emit_copy_diagnostic(tab_id, &t.snap, "cut-confirm-stale", true, out_tx);
        return;
    };
    let frame = t
        .browser
        .focused_frame()
        .or_else(|| t.browser.main_frame())
        .filter(|f| f.is_valid() != 0);
    let Some(frame) = frame else {
        emit_copy_diagnostic(tab_id, &t.snap, "cut-confirm-no-frame", true, out_tx);
        return;
    };
    let live_frame_id = CefString::from(&frame.identifier()).to_string();
    if live_frame_id != pending_cut.frame_id {
        emit_copy_diagnostic(tab_id, &t.snap, "cut-confirm-frame-mismatch", true, out_tx);
        return;
    }
    frame.del();
}
