//! Typed and raw agent CDP dispatch, reply checks and event forwarding for one tab. Every frame,
//! session, context and object rule is decided by `EngineCdpLedger` (`frame_authority.rs`); the
//! app never decides one.

mod dispatch;
mod observer;
mod scanner;

use std::sync::Mutex;

use cef::ImplBrowserHost;
use serde_json::{Value, json};

pub use crate::frame_authority::EngineCdpLedger;
use crate::frame_authority::Reach;
use crate::output::Output;
use crate::wire::EngineMsg;

pub(crate) use dispatch::{handle_site_cookies, handle_typed_cdp_call};
pub use observer::TabCdpObserver;
pub(crate) use observer::{dispatch_ready_first_load, dispatch_released_url_retry};
pub(crate) use scanner::{TopLevelCdp, scan_top_level_cdp};

pub(super) const EXTENSION_SURFACE: &str =
    "Agent browser tools cannot read or act on extension pages or tabs with extension frames.";

/// Hard engine-side byte cap on `Runtime.evaluate` / `Runtime.callFunctionOn` CDP responses
/// (enforced BEFORE JSON parsing and IPC forwarding so giant eval results cannot OOM engine or UI).
pub(crate) const MAX_CDP_EVAL_RESPONSE_BYTES: usize = 1024 * 1024;
/// Hard engine-side byte cap on all other CDP responses (`Page.captureScreenshot`, AX tree, etc.).
pub(crate) const MAX_CDP_RESPONSE_BYTES: usize = 16 * 1024 * 1024;

pub(crate) fn max_cdp_response_bytes(method: &str) -> usize {
    if matches!(method, "Runtime.evaluate" | "Runtime.callFunctionOn") {
        MAX_CDP_EVAL_RESPONSE_BYTES
    } else {
        MAX_CDP_RESPONSE_BYTES
    }
}

/// Sends what a tab's observer queued (resumes, nested auto-attach, frame-tree fetches) after
/// each `cef::do_message_loop_work`, looping until empty (capped at 16 passes) in case a send
/// synchronously delivers another callback into `outbox`.
pub(crate) fn flush_outbox(ledger: &Mutex<EngineCdpLedger>, host: &cef::BrowserHost) {
    for _ in 0..16 {
        let out = std::mem::take(&mut ledger.lock().unwrap().outbox);
        if out.is_empty() {
            break;
        }
        for m in out {
            host.send_dev_tools_message(Some(m.as_bytes()));
        }
    }
}

/// Whether a tab's agent calls are checked against inherited `Default` grants: a controlled,
/// non-isolated, non-preview tab (Guard 1's scope).
pub(crate) fn grant_gated(t: &crate::engine::ManagedTab) -> bool {
    !t.isolated && t.preview.is_none() && t.prompts.agent_driven.load(std::sync::atomic::Ordering::Acquire)
}

/// The granted origin `reach` touches in tab `t`, if any (`Some(None)`: cannot tell, refused).
pub(crate) fn granted_origin(
    t: &crate::engine::ManagedTab,
    permissions: &crate::permissions::PermissionTracker,
    reach: &Reach,
) -> Option<Option<String>> {
    t.cdp_ledger.lock().unwrap().granted_origin(reach, &|o| permissions.has_inherited_default_grant(o))
}

pub(super) fn send_cdp_reply(out_tx: &Output, tab_id: u64, request_id: u64, ok: bool, result: Value) {
    let _ = out_tx.send(EngineMsg::CdpResponse { tab_id, request_id, ok, result });
}

pub(super) fn send_cdp_err(out_tx: &Output, tab_id: u64, request_id: u64, message: impl Into<Value>) {
    send_cdp_reply(out_tx, tab_id, request_id, false, json!({ "message": message.into() }));
}

pub enum CdpPending {
    /// An app call. `typed` carries what a typed reply still needs and the call's session; a raw
    /// call (`None`) is refused at reply time on any extension frame.
    /// `reach` is what an agent call on a controlled `Default` tab can act in, checked again
    /// against inherited grants when the reply comes back (`None`: not checked).
    Raw {
        request_id: u64,
        max_bytes: usize,
        typed: Option<(crate::frame_authority::Post, Option<String>)>,
        reach: Option<Reach>,
        is_tracing_start: bool,
    },
    InputGuard,
    CookieCount(u64),
    ClearSite { request_id: u64, origin: String },
    /// The person's Copy image (`menu_extras.rs`): the image's bytes, an isolated world in its
    /// frame, then the PNG re-encode (falling back to the frame's DOM `<img>` under CSP
    /// `sandbox` and CEF's `download_image`). Nothing of it reaches an agent.
    CopyImageContent { frame_id: String, url: String },
    CopyImageWorld { source: crate::menu_extras::CopyImageSource },
    CopyImageEncode { url: String },
    /// Host-bridged text Copy/Cut (`menu_extras.rs`): isolated world then DOM selection read.
    CopySelectionWorld { cut: bool, session_id: Option<String> },
    CopySelectionRead { cut: bool },
}

pub struct PendingClear {
    pub tab_id: u64,
    pub request_id: u64,
    pub origin: String,
    pub cookies: Vec<(String, String, String)>,
}