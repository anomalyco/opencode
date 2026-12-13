//! Native CEF renderer-DOM selection copy/cut without CDP (`#4091`).
//!
//! Tracks the browser's live selection text and password/`-webkit-text-security` redaction via
//! `RenderHandler::on_text_selection_changed`, and performs host-bridged copy/cut through a
//! targeted `CefProcessMessage` + `CefDOMVisitor` round-trip to the focused frame.

use std::sync::{Arc, Mutex};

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
use crate::wire::EngineMsg;

pub(crate) const MAX_COPIED_TEXT_BYTES: usize = 4 * 1024 * 1024;

const MSG_COPY_SELECTION: &str = "opencode.copy_selection";
const MSG_COPY_SELECTION_RESULT: &str = "opencode.copy_selection_result";
const MAX_DOM_ANCESTOR_DEPTH: usize = 64;

#[derive(Default)]
pub(crate) struct TabSelectionState {
    pub text: String,
    pub redacted: bool,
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
    cut: bool,
    is_password: bool,
    can_cut: bool,
    bytes: Option<&[u8]>,
) {
    let Some(mut msg) = cef::process_message_create(Some(&CefString::from(MSG_COPY_SELECTION_RESULT)))
    else {
        return;
    };
    let Some(args) = msg.argument_list() else {
        return;
    };
    args.set_bool(0, i32::from(cut));
    args.set_bool(1, i32::from(is_password));
    args.set_bool(2, i32::from(can_cut));
    if let Some(data) = bytes.filter(|b| !b.is_empty())
        && let Some(mut bin) = cef::binary_value_create(Some(data))
    {
        args.set_binary(3, Some(&mut bin));
    } else {
        args.set_null(3);
    }
    frame.send_process_message(ProcessId::BROWSER, Some(&mut msg));
}

wrap_domvisitor! {
    struct CopySelectionVisitor {
        frame: Frame,
        cut: bool,
    }

    impl Domvisitor {
        fn visit(&self, document: Option<&mut Domdocument>) {
            let Some(doc) = document else {
                send_copy_selection_result(&self.frame, self.cut, false, false, None);
                return;
            };
            let focused = doc.focused_node();
            let is_password = focused.as_ref().is_some_and(|n| {
                n.is_form_control_element() != 0
                    && n.form_control_element_type() == DomFormControlType::INPUT_PASSWORD
            });
            if is_password {
                send_copy_selection_result(&self.frame, self.cut, true, false, None);
                return;
            }
            let can_cut = can_cut_document(doc, focused.as_ref());
            let raw = if doc.has_selection() != 0 {
                CefString::from(&doc.selection_as_text()).to_string()
            } else {
                String::new()
            };
            let bounded = truncate_utf8_prefix(&raw, MAX_COPIED_TEXT_BYTES);
            let bytes = (!bounded.is_empty()).then_some(bounded.as_bytes());
            send_copy_selection_result(&self.frame, self.cut, false, can_cut, bytes);
        }
    }
}

pub(crate) fn start_copy_selection(tab_id: u64, t: &ManagedTab, cut: bool, out_tx: &Output) {
    let (cached_text, redacted) = {
        let state = t.selection.lock().unwrap();
        (state.text.clone(), state.redacted)
    };
    if redacted {
        return;
    }
    let frame = t
        .browser
        .focused_frame()
        .or_else(|| t.browser.main_frame())
        .filter(|f| f.is_valid() != 0);
    if let Some(frame) = frame
        && let Some(mut msg) = cef::process_message_create(Some(&CefString::from(MSG_COPY_SELECTION)))
        && let Some(args) = msg.argument_list()
    {
        args.set_bool(0, i32::from(cut));
        frame.send_process_message(ProcessId::RENDERER, Some(&mut msg));
        return;
    }
    if !cut && !cached_text.is_empty() {
        let _ = out_tx.send(EngineMsg::CopiedText { tab_id, text: cached_text });
    } else {
        let url = t.snap.lock().unwrap().url.clone();
        let origin = crate::diagnostics::log_origin(&url);
        let _ = out_tx.send(EngineMsg::PageDiagnostic {
            tab_id,
            level: "warn".into(),
            event: "browser copy selection skipped".into(),
            fields: json!({
                "cause": "no-live-frame",
                "cut": cut,
                "origin": origin,
            }),
        });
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
    let cut = msg
        .and_then(|m| m.argument_list())
        .is_some_and(|args| args.size() > 0 && args.get_type(0) == ValueType::BOOL && args.bool(0) != 0);
    let mut visitor = CopySelectionVisitor::new(frame.clone(), cut);
    frame.visit_dom(Some(&mut visitor));
    true
}

pub(crate) fn handle_browser_reply(
    tab_id: u64,
    frame: Option<&Frame>,
    name: &CefStringUserfree,
    msg: Option<&mut ProcessMessage>,
    selection: &Arc<Mutex<TabSelectionState>>,
    out_tx: &Output,
) -> bool {
    if !crate::notification_gate::cef_string_eq_ascii(name, MSG_COPY_SELECTION_RESULT) {
        return false;
    }
    let Some(args) = msg.and_then(|m| m.argument_list()) else {
        return true;
    };
    if args.size() < 4
        || args.get_type(0) != ValueType::BOOL
        || args.get_type(1) != ValueType::BOOL
        || args.get_type(2) != ValueType::BOOL
    {
        return true;
    }
    let cut = args.bool(0) != 0;
    let is_password = args.bool(1) != 0;
    let can_cut = args.bool(2) != 0;
    let dom_text = match args.get_type(3) {
        ValueType::NULL => String::new(),
        ValueType::BINARY => {
            let Some(bin) = args.binary(3) else {
                return true;
            };
            let size = bin.size();
            if size == 0 {
                String::new()
            } else if size > MAX_COPIED_TEXT_BYTES {
                return true;
            } else {
                let mut buf = vec![0u8; size];
                let read = bin.data(Some(&mut buf), 0);
                buf.truncate(read.min(size));
                match String::from_utf8(buf) {
                    Ok(s) => s,
                    Err(_) => return true,
                }
            }
        }
        _ => return true,
    };
    let (cached_text, redacted) = {
        let state = selection.lock().unwrap();
        (state.text.clone(), state.redacted)
    };
    if is_password || redacted {
        return true;
    }
    let text = if !dom_text.is_empty() { dom_text } else { cached_text };
    if !text.is_empty() && (!cut || can_cut) {
        let _ = out_tx.send(EngineMsg::CopiedText { tab_id, text });
        if cut && let Some(f) = frame.filter(|f| f.is_valid() != 0) {
            f.del();
        }
    }
    true
}
