//! The snapshot stage machine's step: accessibility tree, field and box probes, then the output.

use std::collections::HashMap;

use browser_pane::tools::field_value::{DESCRIBE_FIELD_JS, FieldInfo, readable_field};
use browser_pane::tools::frames::parse_frame_tree;
use browser_pane::tools::snapshot::{PreparedSnapshot, prepare_snapshot};
use opencode_kit::browser_rpc::{Outcome, failure_code};
use serde_json::{Value, json};

use super::super::super::session::SessionAttachment;
use super::super::read::{queue_live_frame_refresh, step_live_frame_refresh};
use super::super::{cdp_err_msg, send_rpc_cdp, send_rpc_cdp_in_frame, verify_authorized_state};
use super::format_quad_box;
use super::helpers::op_fail;
use super::stage::{
    CheckFrameStage, FetchBoxesStage, FieldResolveStep, ResolveFieldsStage, SnapshotState, SnapshotStage,
    VerifyPostStage,
};
use super::super::super::super::host::BrowserRpcHost;

const MAX_SNAPSHOT_PROBES: usize = 200;

fn snapshot_prev_and_picked<'a>(
    att: &'a SessionAttachment,
    st: &SnapshotState,
    empty: &'a HashMap<i64, String>,
) -> (&'a HashMap<i64, String>, &'a HashMap<i64, String>) {
    let refs = att.refs.get(&st.host_id);
    let prev = refs
        .and_then(|r| r.previous_for(st.cdp_session.as_deref(), st.frame_id.as_deref()))
        .unwrap_or(empty);
    let picked = if st.cdp_session.is_none() && st.frame_id.is_none() {
        refs.map_or(empty, |r| &r.picked)
    } else {
        empty
    };
    (prev, picked)
}

pub(in super::super) fn step_snapshot(
    att: &mut SessionAttachment,
    app: &mut dyn BrowserRpcHost,
    st: &mut SnapshotState,
    ref_counter: &mut u64,
) -> Option<Outcome> {
    match &mut st.stage {
        SnapshotStage::CheckFrame(stage) => {
            let CheckFrameStage { pending, top_tree } = stage.as_mut();
            match step_live_frame_refresh(att, app, st.host_id, pending, Some(top_tree)) {
                Ok(false) => return None,
                Ok(true) => {}
                Err(msg) => return Some(op_fail(msg)),
            }
            if let Err(o) = verify_authorized_state(
                att,
                app,
                &st.cmd,
                Some(st.expected_gen),
                st.expected_target.as_ref(),
            ) {
                return Some(o);
            }
            let tree = top_tree.as_ref().map(parse_frame_tree).unwrap_or_default();
            let want = st.frame_id.as_deref().unwrap_or("");
            let is_tracked_ext = att
                .frames
                .get(&st.host_id)
                .is_some_and(|f| f.extension_frames.contains(want));
            if tree.extension_frame_ids.contains(want) || is_tracked_ext {
                return Some(op_fail("Agent browser tools cannot inspect extension frames."));
            }
            let (cap_exceeded, tracked_known, oopif_session) = att
                .frames
                .get(&st.host_id)
                .map(|f| (f.frame_cap_exceeded, f.frame_urls.contains_key(want), f.frame_sessions.get(want).cloned()))
                .unwrap_or((false, false, None));
            if cap_exceeded {
                return Some(op_fail("Tab exceeded tracked frame cap; cannot verify frame authorization safely."));
            }
            if !tracked_known || (!tree.frames.iter().any(|f| f.id == want) && oopif_session.is_none()) {
                return Some(op_fail("Frame ID not found in tracked frames. Call browser.frames({tabID})."));
            }
            st.cdp_session.clone_from(&oopif_session);
            let ax_params = json!({ "frameId": want });
            match send_rpc_cdp(app, st.host_id, "Accessibility.getFullAXTree", ax_params, oopif_session) {
                Ok(req) => {
                    st.stage = SnapshotStage::FetchAx { cdp_req: req };
                    None
                }
                Err(e) => Some(op_fail(e)),
            }
        }
        SnapshotStage::FetchAx { cdp_req } => {
            let resp = app.browser_mut().host.take_cdp_response(*cdp_req)?;
            let val = match resp {
                Ok(v) => v,
                Err(e) => return Some(op_fail(cdp_err_msg(&e))),
            };
            let nodes = val.get("nodes").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
            let empty_map = HashMap::new();
            let (prev, picked) = snapshot_prev_and_picked(att, st, &empty_map);
            let prepared = match prepare_snapshot(nodes, st.opts.clone(), prev, picked) {
                Ok(p) => p,
                Err(e) => return Some(Outcome::fail(failure_code::STALE_REF, e)),
            };
            let mut val_queue = prepared.value_targets();
            val_queue.truncate(MAX_SNAPSHOT_PROBES);
            let mut box_queue = prepared.box_targets();
            box_queue.truncate(MAX_SNAPSHOT_PROBES);
            if let Some((first_id, first_name)) = val_queue.pop() {
                match send_rpc_cdp_in_frame(
                    app,
                    st.host_id,
                    "DOM.resolveNode",
                    json!({ "backendNodeId": first_id }),
                    st.cdp_session.clone(),
                    st.frame_id.clone(),
                ) {
                    Ok(req) => {
                        let readable_cap = val_queue.len() + 1;
                        let boxes_cap = box_queue.len();
                        st.stage = SnapshotStage::ResolveFields(Box::new(ResolveFieldsStage {
                            prepared,
                            queue: val_queue,
                            readable: HashMap::with_capacity(readable_cap),
                            boxes: HashMap::with_capacity(boxes_cap),
                            box_queue,
                            step: FieldResolveStep::ResolveNode { id: first_id, name: first_name, cdp_req: req },
                        }));
                        None
                    }
                    Err(_) => Some(finish_snapshot(att, app, st, prepared, &HashMap::new(), &HashMap::new(), ref_counter)),
                }
            } else if !box_queue.is_empty() {
                let boxes_cap = box_queue.len();
                advance_boxes_or_finish(att, app, st, prepared, HashMap::new(), HashMap::with_capacity(boxes_cap), box_queue, ref_counter)
            } else {
                Some(finish_snapshot(att, app, st, prepared, &HashMap::new(), &HashMap::new(), ref_counter))
            }
        }
        SnapshotStage::ResolveFields(stage) => {
            let ResolveFieldsStage { queue, readable, step, .. } = stage.as_mut();
            let cdp_req = match step {
                FieldResolveStep::ResolveNode { cdp_req, .. } | FieldResolveStep::CallDescribe { cdp_req, .. } => *cdp_req,
            };
            let resp = app.browser_mut().host.take_cdp_response(cdp_req)?;
            match step {
                FieldResolveStep::ResolveNode { id, name, .. } => {
                    let elem_id = *id;
                    let object_id = resp.ok().and_then(|v| {
                        v.get("object").and_then(|o| o.get("objectId")).and_then(Value::as_str).map(str::to_owned)
                    });
                    if let Some(oid) = object_id
                        && let Ok(next_req) = send_rpc_cdp(
                            app,
                            st.host_id,
                            "Runtime.callFunctionOn",
                            json!({ "objectId": oid, "functionDeclaration": DESCRIBE_FIELD_JS, "returnByValue": true, "userGesture": false }),
                            st.cdp_session.clone(),
                        )
                    {
                        let elem_name = std::mem::take(name);
                        *step = FieldResolveStep::CallDescribe { id: elem_id, name: elem_name, object_id: oid, cdp_req: next_req };
                        return None;
                    }
                    readable.insert(elem_id, false);
                }
                FieldResolveStep::CallDescribe { id, name, object_id, .. } => {
                    let _ = send_rpc_cdp(app, st.host_id, "Runtime.releaseObject", json!({ "objectId": object_id }), st.cdp_session.clone());
                    let ok_read = resp
                        .ok()
                        .and_then(|v| v.get("result").and_then(|r| r.get("value")).and_then(FieldInfo::from_value))
                        .is_some_and(|fi| readable_field(&fi, name));
                    readable.insert(*id, ok_read);
                }
            }
            if let Some((next_id, next_name)) = queue.pop()
                && let Ok(req) = send_rpc_cdp_in_frame(
                    app, st.host_id, "DOM.resolveNode", json!({ "backendNodeId": next_id }),
                    st.cdp_session.clone(), st.frame_id.clone(),
                )
            {
                *step = FieldResolveStep::ResolveNode { id: next_id, name: next_name, cdp_req: req };
                return None;
            }
            let SnapshotStage::ResolveFields(stage) =
                std::mem::replace(&mut st.stage, SnapshotStage::FetchAx { cdp_req: 0 })
            else {
                return None;
            };
            let ResolveFieldsStage { prepared, readable, boxes, box_queue, .. } = *stage;
            advance_boxes_or_finish(att, app, st, prepared, readable, boxes, box_queue, ref_counter)
        }
        SnapshotStage::FetchBoxes(stage) => {
            let resp = app.browser_mut().host.take_cdp_response(stage.cdp_req)?;
            if let Ok(v) = resp
                && let Some(rect_str) = format_quad_box(&v)
            {
                stage.boxes.insert(stage.current_id, rect_str);
            }
            let SnapshotStage::FetchBoxes(stage) =
                std::mem::replace(&mut st.stage, SnapshotStage::FetchAx { cdp_req: 0 })
            else {
                return None;
            };
            let FetchBoxesStage { prepared, readable, boxes, box_queue, .. } = *stage;
            advance_boxes_or_finish(att, app, st, prepared, readable, boxes, box_queue, ref_counter)
        }
        SnapshotStage::VerifyPost(stage) => {
            match step_live_frame_refresh(att, app, st.host_id, &mut stage.pending, None) {
                Ok(false) => return None,
                Ok(true) => {}
                Err(msg) => return Some(op_fail(msg)),
            }
            let SnapshotStage::VerifyPost(stage) =
                std::mem::replace(&mut st.stage, SnapshotStage::FetchAx { cdp_req: 0 })
            else {
                return None;
            };
            let VerifyPostStage { prepared, readable, boxes, .. } = *stage;
            Some(finish_snapshot(att, app, st, prepared, &readable, &boxes, ref_counter))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn advance_boxes_or_finish(
    att: &mut SessionAttachment,
    app: &mut dyn BrowserRpcHost,
    st: &mut SnapshotState,
    prepared: PreparedSnapshot,
    readable: HashMap<i64, bool>,
    boxes: HashMap<i64, String>,
    mut box_queue: Vec<i64>,
    ref_counter: &mut u64,
) -> Option<Outcome> {
    if let Some(next_id) = box_queue.pop()
        && let Ok(req) = send_rpc_cdp_in_frame(
            app,
            st.host_id,
            "DOM.getContentQuads",
            json!({ "backendNodeId": next_id }),
            st.cdp_session.clone(),
            st.frame_id.clone(),
        )
    {
        st.stage = SnapshotStage::FetchBoxes(Box::new(FetchBoxesStage {
            prepared,
            readable,
            boxes,
            box_queue,
            current_id: next_id,
            cdp_req: req,
        }));
        return None;
    }
    if st.expected_target.is_some() && app.browser().host.tab_open_in_engine(st.host_id) {
        let pending = queue_live_frame_refresh(att, app, st.host_id);
        if !pending.is_empty() {
            st.stage = SnapshotStage::VerifyPost(Box::new(VerifyPostStage { pending, prepared, readable, boxes }));
            return None;
        }
    }
    Some(finish_snapshot(att, app, st, prepared, &readable, &boxes, ref_counter))
}

fn finish_snapshot(
    att: &mut SessionAttachment,
    app: &dyn BrowserRpcHost,
    st: &SnapshotState,
    prepared: PreparedSnapshot,
    readable: &HashMap<i64, bool>,
    boxes: &HashMap<i64, String>,
    ref_counter: &mut u64,
) -> Outcome {
    // Re-verify generation and target before returning snapshot output so a redirect mid-snapshot
    // cannot leak content from an unauthorized origin.
    if let Err(o) = verify_authorized_state(
        att,
        app,
        &st.cmd,
        Some(st.expected_gen),
        st.expected_target.as_ref(),
    ) {
        return o;
    }
    let host_id = st.host_id;
    let empty_map = HashMap::new();
    let (prev, picked) = snapshot_prev_and_picked(att, st, &empty_map);
    let out = prepared.finish(readable, boxes, prev, picked, &mut || {
        *ref_counter = ref_counter.saturating_add(1);
        format!("e{ref_counter}")
    });
    att.refs
        .entry(host_id)
        .or_default()
        .update_from_snapshot(out.refs, st.cdp_session.clone(), st.frame_id.clone());
    let Some(tab) = att.wire_tab(app, host_id) else {
        return op_fail("Tab unavailable.");
    };
    Outcome::ok(json!({ "tab": tab, "content": out.content, "truncated": out.truncated }), Vec::new())
}
