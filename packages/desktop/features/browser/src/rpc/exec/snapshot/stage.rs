//! The snapshot executor's states: frames, the snapshot's own stage machine and its cancel teardown.

use browser_pane::tools::snapshot::{PreparedSnapshot, SnapshotOptions};
use opencode_kit::browser_rpc::{Command, TargetMeta};
use rustc_hash::FxHashMap;
use serde_json::{Value, json};

use super::super::send_rpc_cdp;
use super::helpers::cancel_cdp_pending;
use super::super::super::super::host::BrowserRpcHost;

pub(in super::super) struct FramesState {
    pub host_id: u64,
    pub pending: Vec<(u64, Option<String>)>,
    pub top_tree: Option<Value>,
}

pub(in super::super) struct SnapshotState {
    pub host_id: u64,
    pub frame_id: Option<String>,
    pub cdp_session: Option<String>,
    pub expected_gen: u64,
    pub expected_target: Option<TargetMeta>,
    pub cmd: Command,
    pub opts: SnapshotOptions,
    pub stage: SnapshotStage,
}

impl SnapshotState {
    pub fn cancel_cleanup(&mut self, app: &mut dyn BrowserRpcHost) {
        match &mut self.stage {
            SnapshotStage::CheckFrame(s) => cancel_cdp_pending(app, &mut s.pending),
            SnapshotStage::VerifyPost(s) => cancel_cdp_pending(app, &mut s.pending),
            SnapshotStage::FetchAx { cdp_req } => {
                app.browser_mut().host.cancel_cdp(*cdp_req);
            }
            SnapshotStage::FetchBoxes(s) => {
                app.browser_mut().host.cancel_cdp(s.cdp_req);
            }
            SnapshotStage::ResolveFields(s) => match &s.step {
                FieldResolveStep::ResolveNode { cdp_req, .. } => {
                    app.browser_mut().host.cancel_cdp(*cdp_req);
                }
                FieldResolveStep::CallDescribe { object_id, cdp_req, .. } => {
                    app.browser_mut().host.cancel_cdp(*cdp_req);
                    let _ = send_rpc_cdp(
                        app,
                        self.host_id,
                        "Runtime.releaseObject",
                        json!({ "objectId": object_id }),
                        self.cdp_session.clone(),
                    );
                }
            },
        }
    }
}

pub(in super::super) struct CheckFrameStage {
    pub(super) pending: Vec<(u64, Option<String>)>,
    pub(super) top_tree: Option<Value>,
}

pub(in super::super) struct ResolveFieldsStage {
    pub(super) prepared: PreparedSnapshot,
    pub(super) queue: Vec<(i64, String)>,
    pub(super) readable: FxHashMap<i64, bool>,
    pub(super) boxes: FxHashMap<i64, String>,
    pub(super) box_queue: Vec<i64>,
    pub(super) step: FieldResolveStep,
}

pub(in super::super) struct FetchBoxesStage {
    pub(super) prepared: PreparedSnapshot,
    pub(super) readable: FxHashMap<i64, bool>,
    pub(super) boxes: FxHashMap<i64, String>,
    pub(super) box_queue: Vec<i64>,
    pub(super) current_id: i64,
    pub(super) cdp_req: u64,
}

pub(in super::super) struct VerifyPostStage {
    pub(super) pending: Vec<(u64, Option<String>)>,
    pub(super) prepared: PreparedSnapshot,
    pub(super) readable: FxHashMap<i64, bool>,
    pub(super) boxes: FxHashMap<i64, String>,
}

pub(in super::super) enum SnapshotStage {
    CheckFrame(Box<CheckFrameStage>),
    FetchAx { cdp_req: u64 },
    ResolveFields(Box<ResolveFieldsStage>),
    FetchBoxes(Box<FetchBoxesStage>),
    VerifyPost(Box<VerifyPostStage>),
}

#[cfg(target_pointer_width = "64")]
const _: () = assert!(std::mem::size_of::<SnapshotStage>() <= 16);

pub(in super::super) enum FieldResolveStep {
    ResolveNode { id: i64, name: String, cdp_req: u64 },
    CallDescribe { id: i64, name: String, object_id: String, cdp_req: u64 },
}
