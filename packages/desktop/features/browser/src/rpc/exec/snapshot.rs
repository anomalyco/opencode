//! Frames, deep accessibility snapshot (with OOPIF `sessionId` propagation + post-capture
//! generation/target re-check), find, bounded sensitive-field redaction executors, and shared
//! guarded-tab/ref/CDP-cancel combinators across `rpc/exec/*`.

mod helpers;
mod stage;
mod step;

use browser_pane::tools::frames::parse_frame_tree;
use browser_pane::tools::snapshot::{DEFAULT_MAX_CHARS, SnapshotOptions};
use opencode_kit::browser_rpc::{Command, Outcome, failure_code};
use serde_json::{Value, json};

pub(super) use self::helpers::{
    ResolvedRef, cancel_cdp_pending, cmd_tab_id, op_fail, require_str_arg, resolve_agent_tab, resolve_cmd_ref,
    resolve_guarded_tab, resolve_guarded_wire_tab, resolve_ref_str, resolve_tab_and_guard, resolve_tab_id,
};
pub(super) use self::stage::{FramesState, SnapshotState};
pub(super) use self::step::step_snapshot;
use self::stage::{CheckFrameStage, SnapshotStage};
use super::super::session::SessionAttachment;
use super::read::{queue_live_frame_refresh, step_live_frame_refresh};
use super::{ExecPhase, StepOutcome, send_rpc_cdp};
use super::super::super::host::BrowserRpcHost;

pub(super) fn try_start(
    att: &mut SessionAttachment,
    app: &mut dyn BrowserRpcHost,
    cmd: &Command,
) -> Option<StepOutcome> {
    match cmd.action_type()? {
        "frames" => Some(StepOutcome::from_res(start_frames(att, app, cmd))),
        "snapshot" => Some(StepOutcome::from_res(start_snapshot(att, app, cmd, false))),
        "find" => Some(StepOutcome::from_res(start_snapshot(att, app, cmd, true))),
        _ => None,
    }
}

fn start_frames(att: &mut SessionAttachment, app: &mut dyn BrowserRpcHost, cmd: &Command) -> Result<StepOutcome, Outcome> {
    let (_, host_id) = resolve_guarded_tab(att, app, cmd, "frames")?;
    app.browser_mut().host.set_agent_driven(host_id, true);
    let pending = queue_live_frame_refresh(att, app, host_id);
    if pending.is_empty() {
        return Err(op_fail("Failed to query live frame tree on this tab."));
    }
    Ok(StepOutcome::Pending(ExecPhase::Frames(FramesState { host_id, pending, top_tree: None })))
}

fn start_snapshot(
    att: &mut SessionAttachment,
    app: &mut dyn BrowserRpcHost,
    cmd: &Command,
    is_find: bool,
) -> Result<StepOutcome, Outcome> {
    let (_, host_id) = resolve_guarded_tab(att, app, cmd, if is_find { "find" } else { "snapshot" })?;
    let (root, ref_session, ref_frame) = if let Some(r) = cmd.action.get("ref").and_then(Value::as_str) {
        let (bid, sid, rf) = att
            .refs
            .get(&host_id)
            .and_then(|t| t.resolve(r).map(|(b, s)| (b, s, t.frame_of(r))))
            .ok_or_else(|| {
                Outcome::fail(
                    failure_code::STALE_REF,
                    format!("Element ref {r} is stale or absent. Refresh the snapshot without ref."),
                )
            })?;
        (Some(bid), sid, rf)
    } else {
        (None, None, None)
    };
    // A ref names its own frame (none: the main frame) and wins over the caller's `frameID`
    // (official `chromium.ts:2696-2697`: `selected?.frameID ?? action.frameID`).
    let frame_id = if root.is_some() {
        ref_frame
    } else {
        cmd.action.get("frameID").and_then(Value::as_str).map(str::to_owned)
    };
    let opts = SnapshotOptions {
        root,
        depth: cmd.action.get("depth").and_then(Value::as_u64).map(|v| v as usize),
        text: is_find.then(|| cmd.action.get("text").and_then(Value::as_str).map(str::to_owned)).flatten(),
        interactive: cmd.action.get("interactive").and_then(Value::as_bool).unwrap_or(false),
        boxes: cmd.action.get("boxes").and_then(Value::as_bool).unwrap_or(false),
        max_lines: cmd.action.get("maxLines").and_then(Value::as_u64).map(|v| v as usize),
        max_chars: cmd
            .action
            .get("maxChars")
            .and_then(Value::as_u64)
            .map_or(DEFAULT_MAX_CHARS, |v| (v as usize).clamp(1_000, 100_000)),
    };
    app.browser_mut().host.set_agent_driven(host_id, true);
    let expected_gen = cmd.generation.unwrap_or_else(|| att.generation_of(host_id));
    let expected_target = cmd.target.clone();
    let (cdp_session, stage) = if frame_id.is_some() {
        let pending = queue_live_frame_refresh(att, app, host_id);
        if pending.is_empty() {
            return Err(op_fail("Failed to query live frame tree on this tab."));
        }
        (None, SnapshotStage::CheckFrame(Box::new(CheckFrameStage { pending, top_tree: None })))
    } else {
        let cdp_req = send_rpc_cdp(app, host_id, "Accessibility.getFullAXTree", json!({}), ref_session.clone())
            .map_err(op_fail)?;
        (ref_session, SnapshotStage::FetchAx { cdp_req })
    };
    Ok(StepOutcome::Pending(ExecPhase::Snapshot(SnapshotState {
        host_id,
        frame_id,
        cdp_session,
        expected_gen,
        expected_target,
        cmd: cmd.clone(),
        opts,
        stage,
    })))
}

pub(super) fn step_frames(att: &mut SessionAttachment, app: &mut dyn BrowserRpcHost, st: &mut FramesState) -> Option<Outcome> {
    match step_live_frame_refresh(att, app, st.host_id, &mut st.pending, Some(&mut st.top_tree)) {
        Ok(false) => return None,
        Ok(true) => {}
        Err(msg) => return Some(op_fail(msg)),
    }
    let Some(tab) = att.wire_tab(app, st.host_id) else {
        return Some(op_fail("Tab unavailable."));
    };
    let tracked = att
        .frames
        .get(&st.host_id)
        .map(|f| f.agent_frames(&tab.url))
        .filter(|v| !v.is_empty());
    let frames = if let Some(frames) = tracked {
        Value::Array(frames)
    } else {
        let parsed =
            st.top_tree.as_ref().map(|val| parse_frame_tree(val).frames).unwrap_or_default();
        Value::Array(
            parsed
                .into_iter()
                .map(|frame| {
                    let mut entry =
                        serde_json::Map::with_capacity(3 + usize::from(frame.parent_id.is_some()));
                    entry.insert("id".to_owned(), Value::String(frame.id));
                    if let Some(parent_id) = frame.parent_id {
                        entry.insert("parentID".to_owned(), Value::String(parent_id));
                    }
                    entry.insert("url".to_owned(), Value::String(frame.url));
                    entry.insert("name".to_owned(), Value::String(frame.name));
                    Value::Object(entry)
                })
                .collect(),
        )
    };
    let mut payload = serde_json::Map::with_capacity(2);
    payload.insert("tab".to_owned(), tab.into_value());
    payload.insert("frames".to_owned(), frames);
    Some(Outcome::ok(Value::Object(payload), Vec::new()))
}

pub(super) fn quad_bounds(quad: &[Value]) -> Option<(f64, f64, f64, f64)> {
    if quad.len() < 8 {
        return None;
    }
    let xs = [0, 2, 4, 6].map(|i| quad[i].as_f64().unwrap_or(0.0));
    let ys = [1, 3, 5, 7].map(|i| quad[i].as_f64().unwrap_or(0.0));
    Some((
        xs.into_iter().fold(f64::INFINITY, f64::min),
        ys.into_iter().fold(f64::INFINITY, f64::min),
        xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
        ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
    ))
}

fn format_quad_box(v: &Value) -> Option<String> {
    let (min_x, min_y, max_x, max_y) = quad_bounds(v.get("quads")?.as_array()?.first()?.as_array()?)?;
    let (min_x, min_y) = (min_x.round() as i64, min_y.round() as i64);
    let (max_x, max_y) = (max_x.round() as i64, max_y.round() as i64);
    Some(format!("{min_x},{min_y} {}x{}", (max_x - min_x).max(0), (max_y - min_y).max(0)))
}
