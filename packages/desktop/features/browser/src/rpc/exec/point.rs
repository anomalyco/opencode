//! Resolves an element ref to page-viewport center `(x, y)` across nested same-process and
//! cross-origin OOPIF iframes, matching official `rect` (`packages/gui-plugins/src/browser/chromium.ts`
//! at `db2d889c0e24daf7b34c8dede641fb01fcd02c00`).

use std::collections::VecDeque;

use opencode_kit::browser_rpc::{Outcome, failure_code};
use serde_json::{Value, json};

use super::super::session::SessionAttachment;
use super::cdp_err_msg;
use super::super::super::host::BrowserRpcHost;

const ELEMENT_RECT_JS: &str = r#"function() {
  if (!this.isConnected) throw new Error('browser.detached_ref');
  const r = this.getBoundingClientRect();
  return { x: r.x, y: r.y, width: r.width, height: r.height };
}"#;

/// Official `chromium.ts` iframe owner box: border offset (`clientLeft`/`clientTop`) scaled by CSS
/// transform scale (`r.width / offsetWidth`, `r.height / offsetHeight`).
const IFRAME_BOX_JS: &str = r#"function() {
  const r = this.getBoundingClientRect();
  const sx = this.offsetWidth ? r.width / this.offsetWidth : 1;
  const sy = this.offsetHeight ? r.height / this.offsetHeight : 1;
  return { x: r.x + this.clientLeft * sx, y: r.y + this.clientTop * sy, scaleX: sx, scaleY: sy };
}"#;

pub(super) type ElementRef = (i64, Option<String>, Option<String>);

enum Stage {
    Scroll { cdp_req: u64 },
    ResolveElem { cdp_req: u64 },
    MeasureElem { cdp_req: u64, object_id: String },
    OwnerFrame { cdp_req: u64, parent_frame: String, parent_session: Option<String> },
    ResolveOwner { cdp_req: u64, parent_session: Option<String> },
    MeasureOwner { cdp_req: u64, object_id: String, parent_session: Option<String> },
    /// Mobile device emulation visual-viewport pan offset (`chromium.ts:2487-2492`).
    MobileVisualOffset { cdp_req: u64, scale: f64 },
}

impl Stage {
    fn cdp_req(&self) -> u64 {
        match self {
            Self::Scroll { cdp_req }
            | Self::ResolveElem { cdp_req }
            | Self::MeasureElem { cdp_req, .. }
            | Self::OwnerFrame { cdp_req, .. }
            | Self::ResolveOwner { cdp_req, .. }
            | Self::MeasureOwner { cdp_req, .. }
            | Self::MobileVisualOffset { cdp_req, .. } => *cdp_req,
        }
    }
}

pub(super) struct PointResolver {
    host_id: u64,
    target: ElementRef,
    ancestors: VecDeque<(String, String, Option<String>)>,
    rect: (f64, f64, f64, f64),
    stage: Stage,
}

fn stale_ref_fail(msg: impl Into<String>) -> Outcome {
    Outcome::fail(failure_code::STALE_REF, msg)
}

fn op_failed(msg: impl Into<String>) -> Outcome {
    Outcome::fail(failure_code::OPERATION_FAILED, msg)
}

fn call_fn_params(oid: &str, decl: &str) -> Value {
    json!({ "objectId": oid, "functionDeclaration": decl, "returnByValue": true, "userGesture": false })
}

fn extract_object_id(val: &Value, err_msg: &str) -> Result<String, Outcome> {
    val.get("object")
        .and_then(|o| o.get("objectId"))
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or_else(|| stale_ref_fail(err_msg))
}

fn send_point_cdp(app: &mut dyn BrowserRpcHost, host_id: u64, method: &str, params: Value, sid: Option<String>) -> Result<u64, Outcome> {
    app.browser_mut().host.send_typed_cdp(host_id, method, params, sid).map_err(op_failed)
}

fn send_point_cdp_in_frame(
    app: &mut dyn BrowserRpcHost, host_id: u64, method: &str, params: Value, sid: Option<String>, frame: Option<String>,
) -> Result<u64, Outcome> {
    app.browser_mut().host.send_typed_cdp_in_frame(host_id, method, params, sid, frame).map_err(op_failed)
}

fn release_point_obj(app: &mut dyn BrowserRpcHost, host_id: u64, oid: String, sid: Option<String>) {
    let _ = app.browser_mut().host.send_typed_cdp(host_id, "Runtime.releaseObject", json!({ "objectId": oid }), sid);
}

impl PointResolver {
    pub fn start(att: &SessionAttachment, app: &mut dyn BrowserRpcHost, host_id: u64, target: ElementRef) -> Result<Self, Outcome> {
        Self::start_with_scroll(att, app, host_id, target, true)
    }

    pub fn start_with_scroll(
        att: &SessionAttachment, app: &mut dyn BrowserRpcHost, host_id: u64, target: ElementRef, scroll: bool,
    ) -> Result<Self, Outcome> {
        let effective_frame = target.2.clone().or_else(|| {
            let sid = target.1.as_deref()?;
            att.frames.get(&host_id).and_then(|f| {
                f.frame_sessions.iter().find(|(_, s)| s.as_str() == sid).map(|(fid, _)| fid.clone())
            })
        });
        let ancestors = att
            .frames
            .get(&host_id)
            .map(|f| f.ancestor_owners(effective_frame.as_deref()))
            .unwrap_or_default();
        let method = if scroll { "DOM.scrollIntoViewIfNeeded" } else { "DOM.resolveNode" };
        let cdp_req = send_point_cdp_in_frame(
            app, host_id, method, json!({ "backendNodeId": target.0 }), target.1.clone(), effective_frame.clone(),
        )?;
        let stage = if scroll { Stage::Scroll { cdp_req } } else { Stage::ResolveElem { cdp_req } };
        Ok(Self {
            host_id,
            target: (target.0, target.1, effective_frame),
            ancestors: VecDeque::from(ancestors),
            rect: (0.0, 0.0, 0.0, 0.0),
            stage,
        })
    }

    /// The element's box in page-viewport CSS pixels, once `step` answered `Ok`.
    pub fn rect(&self) -> (f64, f64, f64, f64) {
        self.rect
    }

    pub fn cancel_cleanup(&mut self, app: &mut dyn BrowserRpcHost) {
        app.browser_mut().host.cancel_cdp(self.stage.cdp_req());
        let obj = match &self.stage {
            Stage::MeasureElem { object_id, .. } => Some((object_id.clone(), self.target.1.clone())),
            Stage::MeasureOwner { object_id, parent_session, .. } => Some((object_id.clone(), parent_session.clone())),
            _ => None,
        };
        if let Some((oid, sid)) = obj {
            release_point_obj(app, self.host_id, oid, sid);
        }
    }

    pub fn step(&mut self, app: &mut dyn BrowserRpcHost) -> Option<Result<(f64, f64), Outcome>> {
        let resp = app.browser_mut().host.take_cdp_response(self.stage.cdp_req())?;
        let prev = std::mem::replace(&mut self.stage, Stage::Scroll { cdp_req: 0 });
        match prev {
            Stage::Scroll { .. } => {
                if let Err(e) = resp {
                    return Some(Err(stale_ref_fail(cdp_err_msg(&e))));
                }
                match send_point_cdp_in_frame(
                    app, self.host_id, "DOM.resolveNode", json!({ "backendNodeId": self.target.0 }),
                    self.target.1.clone(), self.target.2.clone(),
                ) {
                    Ok(cdp_req) => { self.stage = Stage::ResolveElem { cdp_req }; None }
                    Err(o) => Some(Err(o)),
                }
            }
            Stage::ResolveElem { .. } => {
                let val = match resp {
                    Ok(v) => v,
                    Err(e) => return Some(Err(stale_ref_fail(cdp_err_msg(&e)))),
                };
                let oid = match extract_object_id(&val, "Element ref could not be resolved. Refresh the snapshot first.") {
                    Ok(id) => id,
                    Err(o) => return Some(Err(o)),
                };
                match send_point_cdp_in_frame(
                    app, self.host_id, "Runtime.callFunctionOn", call_fn_params(&oid, ELEMENT_RECT_JS),
                    self.target.1.clone(), self.target.2.clone(),
                ) {
                    Ok(cdp_req) => { self.stage = Stage::MeasureElem { cdp_req, object_id: oid }; None }
                    Err(o) => { release_point_obj(app, self.host_id, oid, self.target.1.clone()); Some(Err(o)) }
                }
            }
            Stage::MeasureElem { object_id, .. } => {
                release_point_obj(app, self.host_id, object_id, self.target.1.clone());
                let val = match check_call_val(resp) {
                    Ok(v) => v,
                    Err(o) => return Some(Err(o)),
                };
                let (Some(x), Some(y), Some(w), Some(h)) = (
                    finite_f64(&val, "x"), finite_f64(&val, "y"), finite_f64(&val, "width"), finite_f64(&val, "height"),
                ) else {
                    return Some(Err(stale_ref_fail("Element has no visible layout box. Refresh the snapshot first.")));
                };
                if w <= 0.0 || h <= 0.0 {
                    return Some(Err(stale_ref_fail("Element has no visible layout box. Refresh the snapshot first.")));
                }
                self.rect = (x, y, w, h);
                self.advance_ancestor(app)
            }
            Stage::OwnerFrame { parent_frame, parent_session, .. } => {
                let val = match resp {
                    Ok(v) => v,
                    Err(e) => return Some(Err(stale_ref_fail(cdp_err_msg(&e)))),
                };
                let Some(owner_bid) = val.get("backendNodeId").and_then(Value::as_i64) else {
                    return Some(Err(stale_ref_fail("Iframe owner element could not be resolved. Refresh the snapshot first.")));
                };
                match send_point_cdp_in_frame(
                    app, self.host_id, "DOM.resolveNode", json!({ "backendNodeId": owner_bid }),
                    parent_session.clone(), Some(parent_frame),
                ) {
                    Ok(cdp_req) => { self.stage = Stage::ResolveOwner { cdp_req, parent_session }; None }
                    Err(o) => Some(Err(o)),
                }
            }
            Stage::ResolveOwner { parent_session, .. } => {
                let val = match resp {
                    Ok(v) => v,
                    Err(e) => return Some(Err(stale_ref_fail(cdp_err_msg(&e)))),
                };
                let oid = match extract_object_id(&val, "Iframe owner element could not be resolved. Refresh the snapshot first.") {
                    Ok(id) => id,
                    Err(o) => return Some(Err(o)),
                };
                match send_point_cdp(app, self.host_id, "Runtime.callFunctionOn", call_fn_params(&oid, IFRAME_BOX_JS), parent_session.clone()) {
                    Ok(cdp_req) => { self.stage = Stage::MeasureOwner { cdp_req, object_id: oid, parent_session }; None }
                    Err(o) => { release_point_obj(app, self.host_id, oid, parent_session); Some(Err(o)) }
                }
            }
            Stage::MeasureOwner { object_id, parent_session, .. } => {
                release_point_obj(app, self.host_id, object_id, parent_session);
                let val = match check_call_val(resp) {
                    Ok(v) => v,
                    Err(o) => return Some(Err(o)),
                };
                let (Some(bx), Some(by), Some(sx), Some(sy)) = (
                    finite_f64(&val, "x"), finite_f64(&val, "y"), finite_f64(&val, "scaleX"), finite_f64(&val, "scaleY"),
                ) else {
                    return Some(Err(stale_ref_fail("Iframe layout box could not be measured. Refresh the snapshot first.")));
                };
                self.rect = (bx + self.rect.0 * sx, by + self.rect.1 * sy, self.rect.2 * sx, self.rect.3 * sy);
                self.advance_ancestor(app)
            }
            Stage::MobileVisualOffset { scale, .. } => {
                let val = match resp {
                    Ok(v) => v,
                    Err(e) => return Some(Err(op_failed(cdp_err_msg(&e)))),
                };
                let vp = val.get("cssVisualViewport");
                let off_x = vp.and_then(|v| finite_f64(v, "offsetX")).unwrap_or(0.0);
                let off_y = vp.and_then(|v| finite_f64(v, "offsetY")).unwrap_or(0.0);
                let (x, y, w, h) = self.rect;
                Some(Ok((((x - off_x) + w / 2.0) * scale, ((y - off_y) + h / 2.0) * scale)))
            }
        }
    }

    fn advance_ancestor(&mut self, app: &mut dyn BrowserRpcHost) -> Option<Result<(f64, f64), Outcome>> {
        let Some((child_fid, parent_fid, parent_session)) = self.ancestors.pop_front() else {
            let (scale, is_mobile) = app.browser().host.tab(self.host_id).map_or((1.0, false), |t| t.emulation_info());
            if is_mobile {
                return match send_point_cdp(app, self.host_id, "Page.getLayoutMetrics", json!({}), None) {
                    Ok(cdp_req) => { self.stage = Stage::MobileVisualOffset { cdp_req, scale }; None }
                    Err(o) => Some(Err(o)),
                };
            }
            let (x, y, w, h) = self.rect;
            return Some(Ok(((x + w / 2.0) * scale, (y + h / 2.0) * scale)));
        };
        match send_point_cdp(app, self.host_id, "DOM.getFrameOwner", json!({ "frameId": child_fid }), parent_session.clone()) {
            Ok(cdp_req) => { self.stage = Stage::OwnerFrame { cdp_req, parent_frame: parent_fid, parent_session }; None }
            Err(o) => Some(Err(o)),
        }
    }
}

fn check_call_val(resp: Result<Value, Value>) -> Result<Value, Outcome> {
    let val = resp.map_err(|e| stale_ref_fail(cdp_err_msg(&e)))?;
    if let Some(ex) = val.get("exceptionDetails") {
        let desc = ex
            .get("exception")
            .and_then(|e| e.get("description"))
            .and_then(Value::as_str)
            .or_else(|| ex.get("text").and_then(Value::as_str))
            .unwrap_or("Page script error");
        if super::is_detached_ref(desc) {
            return Err(stale_ref_fail("Element is no longer attached to the page. Refresh the snapshot first."));
        }
        return Err(op_failed(super::page_exception(
            desc, "The page's JavaScript threw while the browser tool located the element.", false,
        )));
    }
    Ok(val.get("result").and_then(|r| r.get("value")).cloned().unwrap_or(Value::Null))
}

fn finite_f64(v: &Value, key: &str) -> Option<f64> {
    v.get(key).and_then(Value::as_f64).filter(|n| n.is_finite())
}
