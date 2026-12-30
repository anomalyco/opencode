//! Dispatch queued browser input steps and apply their CDP responses.

use std::collections::VecDeque;
use std::time::Duration;

use browser_pane::tools::keys::parse_key_chord;
use opencode_kit::browser_rpc::{Outcome, failure_code};
use rune::time::Instant;
use serde_json::{Value, json};

use super::super::{cdp_err_msg, is_detached_ref, op_fail, page_exception};
use super::{InputState, InputStep, PointResolver, SessionAttachment, push_click_steps};
use super::super::super::super::host::BrowserRpcHost;

const DRAG_INTERCEPT_WAIT: Duration = Duration::from_secs(2);
const CHECK_DRAGGABLE_JS: &str = "function() { return Boolean(this.draggable); }";

const CHECK_EDITABLE_JS: &str = r#"function() {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  if (this.disabled || this.readOnly) return '';
  if (this instanceof HTMLTextAreaElement || this.isContentEditable) return 'text';
  if (!(this instanceof HTMLInputElement)) return '';
  if (['date','time','datetime-local','month','week'].includes(this.type)) return 'structured';
  if (!['file','checkbox','radio','button','submit','reset','image','hidden','range','color'].includes(this.type)) return 'text';
  return '';
}"#;

const SET_STRUCTURED_JS: &str = r#"function(value) {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  const previous = this.value;
  this.focus();
  this.value = value;
  if (this.value !== value) {
    this.value = previous;
    throw new Error('The ' + this.type + ' input rejected this value and keeps its previous one.');
  }
  this.dispatchEvent(new Event('input', { bubbles: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#;

const SELECT_OPTIONS_JS: &str = r#"function(values) {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  if (!(this instanceof HTMLSelectElement) || this.disabled)
    throw new Error('Target is not an enabled HTML select. Take a fresh snapshot and choose an enabled dropdown ref.');
  if (!this.multiple && values.length !== 1)
    throw new Error('This dropdown accepts exactly one value; pass a one-item values array.');
  for (const value of values)
    if (!Array.from(this.options).some(o => o.value === value && !o.disabled))
      throw new Error('Option value was not found or is disabled. Inspect option values with browser.evaluate before retrying browser.select.');
  for (const option of this.options) option.selected = values.includes(option.value);
  this.dispatchEvent(new Event('input', { bubbles: true }));
  this.dispatchEvent(new Event('change', { bubbles: true }));
  return true;
}"#;

const CHECK_PRE_JS: &str = r#"function(checked) {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  if (!(this instanceof HTMLInputElement) || !['checkbox','radio'].includes(this.type) || this.disabled)
    throw new Error('Target is not an enabled checkbox or radio. Take a fresh snapshot and choose the correct ref.');
  if (this.type === 'radio' && this.checked && !checked)
    throw new Error('A selected radio cannot be cleared by clicking it. Select a different radio in its group instead.');
  return Boolean(this.checked);
}"#;

const CHECK_POST_JS: &str = r#"function() {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  return Boolean(this.checked);
}"#;

fn call_fn(app: &mut dyn BrowserRpcHost, st: &InputState, decl: &str, arg: Option<Value>) -> Result<Option<u64>, String> {
    let Some(oid) = st.saved_obj.as_deref() else {
        return Err("Element ref could not be resolved.".into());
    };
    let mut params = json!({
        "objectId": oid,
        "functionDeclaration": decl,
        "returnByValue": true,
        "userGesture": false,
    });
    if let Some(a) = arg {
        params["arguments"] = json!([{ "value": a }]);
    }
    app.browser_mut().host.send_typed_cdp_in_frame(st.host_id, "Runtime.callFunctionOn", params, st.obj_session.clone(), st.obj_frame.clone()).map(Some)
}

pub(super) fn dispatch_next_step(att: &SessionAttachment, app: &mut dyn BrowserRpcHost, st: &mut InputState, now: Instant) -> Option<Outcome> {
    let step = st.steps.pop_front()?;
    let hid = st.host_id;
    let res: Result<Option<u64>, String> = match &step {
        InputStep::ResolvePoint(target) => match PointResolver::start(att, app, hid, target.clone()) {
            Ok(resolver) => {
                st.point = Some(resolver);
                return None;
            }
            Err(o) => return Some(o),
        },
        InputStep::ResolvePointNoScroll(target) => match PointResolver::start_with_scroll(att, app, hid, target.clone(), false) {
            Ok(resolver) => {
                st.point = Some(resolver);
                return None;
            }
            Err(o) => return Some(o),
        },
        InputStep::StoreFromCenter => {
            st.saved_from = st.saved_pos;
            return None;
        }
        InputStep::DispatchMouse { kind, button, click_count, modifiers } => {
            let Some((x, y)) = st.saved_pos else {
                return Some(op_fail("Missing element coordinates."));
            };
            let mut params = json!({ "type": kind, "x": x.round(), "y": y.round(), "modifiers": modifiers });
            if *click_count > 0 {
                params["button"] = json!(button);
                params["clickCount"] = json!(click_count);
            }
            let sent = app.browser_mut().host.send_typed_cdp(hid, "Input.dispatchMouseEvent", params, None);
            match *kind {
                "mousePressed" if sent.is_ok() => st.pressed = Some((x, y, button.clone())),
                "mouseReleased" => st.pressed = None,
                _ => {}
            }
            sent.map(Some)
        }
        InputStep::SendInput { method, params } => {
            if *method == "Input.dispatchMouseEvent" {
                let at = |k: &str| params.get(k).and_then(Value::as_f64).unwrap_or(0.0);
                match params.get("type").and_then(Value::as_str) {
                    Some("mousePressed") => st.pressed = Some((at("x"), at("y"), params.get("button").and_then(Value::as_str).unwrap_or("left").to_owned())),
                    Some("mouseReleased") => st.pressed = None,
                    // The button stays down across a drag's moves: release it where the pointer is.
                    Some("mouseMoved") => st.pressed.iter_mut().for_each(|p| (p.0, p.1) = (at("x"), at("y"))),
                    _ => {}
                }
            }
            app.browser_mut().host.send_typed_cdp(hid, *method, params.clone(), None).map(Some)
        }
        InputStep::CheckDraggable => call_fn(app, st, CHECK_DRAGGABLE_JS, None),
        InputStep::SetInterceptDrags(enabled) => {
            st.intercepting_drags = *enabled;
            app.browser_mut().host.send_typed_cdp(hid, "Input.setInterceptDrags", json!({ "enabled": enabled }), None).map(Some)
        }
        InputStep::ExpandDragMotion => {
            let (Some((fx, fy)), Some((tx, ty))) = (st.saved_from, st.saved_pos) else {
                return Some(op_fail("Missing drag endpoints."));
            };
            // Enqueue each step sequentially (never pipelined fire-and-forget) so any InputGuard
            // refusal aborts cleanly and releases `SetInterceptDrags(false)` (`review-rd294.md` #8).
            let mut seq = Vec::with_capacity(12);
            seq.push(InputStep::SendInput { method: "Input.dispatchMouseEvent", params: json!({ "type": "mouseMoved", "x": fx.round(), "y": fy.round() }) });
            seq.push(InputStep::SendInput { method: "Input.dispatchMouseEvent", params: json!({ "type": "mousePressed", "x": fx.round(), "y": fy.round(), "button": "left", "buttons": 1, "clickCount": 1 }) });
            for i in 1..=10 {
                let t = f64::from(i) / 10.0;
                let (mx, my) = (fx + (tx - fx) * t, fy + (ty - fy) * t);
                seq.push(InputStep::SendInput { method: "Input.dispatchMouseEvent", params: json!({ "type": "mouseMoved", "x": mx.round(), "y": my.round(), "button": "left", "buttons": 1 }) });
            }
            for item in seq.into_iter().rev() {
                st.steps.push_front(item);
            }
            return None;
        }
        InputStep::WaitDragData => {
            if st.html5_drag && st.drag_data.is_none() {
                st.drag_deadline = Some(now + DRAG_INTERCEPT_WAIT);
            }
            return None;
        }
        InputStep::ExpandFinishDrag => {
            let Some((tx, ty)) = st.saved_pos else {
                return Some(op_fail("Missing drag target coordinates."));
            };
            let mut seq = Vec::with_capacity(5);
            if let Some(data) = st.drag_data.take() {
                for kind in ["dragEnter", "dragOver", "drop"] {
                    seq.push(InputStep::SendInput {
                        method: "Input.dispatchDragEvent",
                        params: json!({ "type": kind, "x": tx.round(), "y": ty.round(), "data": data }),
                    });
                }
            }
            if st.intercepting_drags {
                seq.push(InputStep::SetInterceptDrags(false));
            }
            seq.push(InputStep::SendInput {
                method: "Input.dispatchMouseEvent",
                params: json!({ "type": "mouseReleased", "x": tx.round(), "y": ty.round(), "button": "left", "clickCount": 1 }),
            });
            for item in seq.into_iter().rev() {
                st.steps.push_front(item);
            }
            return None;
        }
        InputStep::ResolveNode((bid, sid, fid)) => {
            st.obj_session.clone_from(sid);
            st.obj_frame.clone_from(fid);
            app.browser_mut().host.send_typed_cdp_in_frame(hid, "DOM.resolveNode", json!({ "backendNodeId": bid }), sid.clone(), fid.clone()).map(Some)
        }
        InputStep::CheckEditable { .. } => call_fn(app, st, CHECK_EDITABLE_JS, None),
        InputStep::SetStructured { text } => call_fn(app, st, SET_STRUCTURED_JS, Some(json!(text))),
        InputStep::FocusNode((bid, sid, fid)) => app.browser_mut().host.send_typed_cdp_in_frame(hid, "DOM.focus", json!({ "backendNodeId": bid }), sid.clone(), fid.clone()).map(Some),
        InputStep::InsertText(text) => app.browser_mut().host.send_typed_cdp(hid, "Input.insertText", json!({ "text": text }), None).map(Some),
        InputStep::DispatchKey(spec) => {
            let mut down = json!({ "type": "keyDown", "key": spec.key, "windowsVirtualKeyCode": spec.windows_virtual_key_code, "modifiers": spec.modifiers });
            let mut up = json!({ "type": "keyUp", "key": spec.key, "windowsVirtualKeyCode": spec.windows_virtual_key_code, "modifiers": spec.modifiers });
            if !spec.code.is_empty() {
                down["code"] = json!(spec.code);
                up["code"] = json!(spec.code);
            }
            if let Some(txt) = &spec.text {
                down["text"] = json!(txt);
            }
            if !spec.commands.is_empty() {
                down["commands"] = json!(spec.commands);
            }
            st.steps.push_front(InputStep::SendInput { method: "Input.dispatchKeyEvent", params: up });
            st.steps.push_front(InputStep::SendInput { method: "Input.dispatchKeyEvent", params: down });
            return None;
        }
        InputStep::CallSelect(values) => call_fn(app, st, SELECT_OPTIONS_JS, Some(json!(values))),
        InputStep::CallCheckPre { checked, .. } => call_fn(app, st, CHECK_PRE_JS, Some(json!(checked))),
        InputStep::CallCheckPost { .. } => call_fn(app, st, CHECK_POST_JS, None),
        InputStep::ReleaseObject => {
            release_saved_obj(app, st);
            return None;
        }
        InputStep::GetViewportCenter => app.browser_mut().host.send_typed_cdp(hid, "Page.getLayoutMetrics", json!({}), None).map(Some),
        InputStep::DispatchWheel { dx, dy } => {
            let (x, y) = st.saved_pos.unwrap_or((400.0, 300.0));
            app.browser_mut().host.send_typed_cdp(hid, "Input.dispatchMouseEvent", json!({ "type": "mouseWheel", "x": x.round(), "y": y.round(), "deltaX": dx, "deltaY": dy }), None).map(Some)
        }
    };
    match res {
        Ok(Some(req_id)) => {
            st.current = Some((step, req_id));
            None
        }
        Ok(None) => None,
        Err(msg) => Some(op_fail(msg)),
    }
}

pub(super) fn handle_step_response(app: &dyn BrowserRpcHost, st: &mut InputState, step: InputStep, resp: Result<Value, Value>) -> Result<(), Outcome> {
    let val = match resp {
        Ok(v) => v,
        Err(e) => {
            let code = if matches!(step, InputStep::ResolveNode(_)) {
                failure_code::STALE_REF
            } else {
                failure_code::OPERATION_FAILED
            };
            return Err(Outcome::fail(code, cdp_err_msg(&e)));
        }
    };
    if let Some(ex) = val.get("exceptionDetails") {
        let desc = ex
            .get("exception")
            .and_then(|e| e.get("description"))
            .and_then(Value::as_str)
            .or_else(|| ex.get("text").and_then(Value::as_str))
            .unwrap_or("Page script error");
        if is_detached_ref(desc) {
            return Err(Outcome::fail(failure_code::STALE_REF, "Element is no longer attached to the page. Refresh the snapshot first."));
        }
        return Err(op_fail(page_exception(desc, "The page's JavaScript threw while the browser tool acted on the element.", true)));
    }
    match step {
        InputStep::CheckDraggable => {
            st.html5_drag = val.get("result").and_then(|r| r.get("value")).and_then(Value::as_bool).unwrap_or(false);
        }
        InputStep::ResolveNode(_) => {
            let Some(oid) = val.get("object").and_then(|o| o.get("objectId")).and_then(Value::as_str) else {
                return Err(Outcome::fail(failure_code::STALE_REF, "Element ref could not be resolved. Refresh the snapshot first."));
            };
            st.saved_obj = Some(oid.to_owned());
        }
        InputStep::CheckEditable { bid, text } => {
            let kind = val.get("result").and_then(|r| r.get("value")).and_then(Value::as_str).unwrap_or("");
            match kind {
                "structured" => {
                    st.steps.push_front(InputStep::ReleaseObject);
                    st.steps.push_front(InputStep::SetStructured { text });
                }
                "text" => {
                    let sel = parse_key_chord(if cfg!(target_os = "macos") { "Meta+A" } else { "Control+A" }).map_err(op_fail)?;
                    let bs = parse_key_chord("Backspace").map_err(op_fail)?;
                    st.steps.push_front(InputStep::ReleaseObject);
                    if !text.is_empty() {
                        st.steps.push_front(InputStep::InsertText(text));
                    }
                    st.steps.push_front(InputStep::DispatchKey(bs));
                    st.steps.push_front(InputStep::DispatchKey(sel));
                    st.steps.push_front(InputStep::FocusNode(bid));
                }
                _ => {
                    return Err(op_fail(
                        "Target is not an enabled editable text field. Use browser.select for dropdowns, browser.check for checkboxes/radios, or browser.files.upload for file inputs.",
                    ));
                }
            }
        }
        InputStep::CallCheckPre { bid, checked } => {
            let current = val.get("result").and_then(|r| r.get("value")).and_then(Value::as_bool).unwrap_or(false);
            if current != checked {
                let mut click_seq = VecDeque::new();
                push_click_steps(&mut click_seq, bid, "left".into(), 1, 0);
                st.steps.push_front(InputStep::ReleaseObject);
                st.steps.push_front(InputStep::CallCheckPost { checked });
                while let Some(s) = click_seq.pop_back() {
                    st.steps.push_front(s);
                }
            } else {
                st.steps.push_front(InputStep::ReleaseObject);
            }
        }
        InputStep::CallCheckPost { checked } => {
            let now_checked = val.get("result").and_then(|r| r.get("value")).and_then(Value::as_bool).unwrap_or(false);
            if now_checked != checked {
                return Err(op_fail(
                    "The page did not keep the requested checked state. Inspect the current snapshot before retrying.",
                ));
            }
        }
        InputStep::GetViewportCenter => {
            let vp = val.get("cssVisualViewport").or_else(|| val.get("visualViewport"));
            let w = vp.and_then(|v| v.get("clientWidth")).and_then(Value::as_f64).unwrap_or(800.0);
            let h = vp.and_then(|v| v.get("clientHeight")).and_then(Value::as_f64).unwrap_or(600.0);
            let scale = app.browser().host.tab(st.host_id).map_or(1.0, |t| t.emulation_info().0);
            st.saved_pos = Some(((w / 2.0) * scale, (h / 2.0) * scale));
        }
        _ => {}
    }
    Ok(())
}

pub(super) fn release_saved_obj(app: &mut dyn BrowserRpcHost, st: &mut InputState) {
    if let Some(oid) = st.saved_obj.take() {
        app.browser_mut().host.send_typed_cdp_in_frame(st.host_id, "Runtime.releaseObject", json!({ "objectId": oid }), st.obj_session.clone(), st.obj_frame.clone()).ok();
    }
}
