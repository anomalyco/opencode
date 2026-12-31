//! CDP calls and cancellation for a [`crate::BrowserHost`].

use crate::protocol::HostMsg;

impl crate::BrowserHost {
    /// Discards any buffered or future CDP response for `request_id` so cancelled commands never
    /// leak orphaned entries in `cdp_responses`.
    pub fn cancel_cdp(&mut self, request_id: u64) {
        self.cdp_responses.remove(&request_id);
        if let Some(pos) = self.cdp_response_order.iter().position(|&id| id == request_id) {
            self.cdp_response_order.remove(pos);
        }
        if self.cancelled_cdp.len() >= 1_024 {
            self.cancelled_cdp.pop_front();
        }
        self.cancelled_cdp.push_back(request_id);
    }

    pub fn has_cdp_events(&self) -> bool { !self.cdp_events.is_empty() }

    /// Sends a typed CDP call allowed by [`crate::policy::check_typed_cdp`] exclusively for native
    /// Rust `browse` bridge (never exposed to untrusted plugins). Falls back
    /// to `HostMsg::CdpCall` for methods already permitted by `check_cdp`.
    pub fn send_typed_cdp(
        &mut self,
        tab_id: u64,
        method: impl Into<String>,
        params: serde_json::Value,
        session_id: Option<String>,
    ) -> Result<u64, String> {
        self.send_typed_cdp_in_frame(tab_id, method, params, session_id, None)
    }

    /// As [`Self::send_typed_cdp`], naming the frame an element ref came from (`frame_id`), which
    /// the engine checks before the call and again on its reply.
    pub fn send_typed_cdp_in_frame(
        &mut self,
        tab_id: u64,
        method: impl Into<String>,
        params: serde_json::Value,
        session_id: Option<String>,
        frame_id: Option<String>,
    ) -> Result<u64, String> {
        self.require_connected()?;
        let method = method.into();
        crate::policy::check_typed_cdp(&method, &params, self.engine_policy())?;
        if self.engine_agent_tools() {
            return Ok(self.send_request(|request_id| HostMsg::TypedCdpCall {
                tab_id, request_id, method, params, session_id, frame_id,
            }));
        }
        self.check_and_send_cdp(tab_id, method, params, session_id)
    }

    /// Navigates an existing isolated preview tab in place within its current grant, returning the
    /// `request_id` answered by `EngineMsg::CdpResponse` (same shape as `Page.navigate`).
    pub fn navigate_preview_in_place(
        &mut self,
        tab_id: u64,
        spec: crate::protocol::PreviewSpec,
    ) -> Result<u64, String> {
        self.require_connected()?;
        if !self.engine_preview() {
            return Err("Previews require an updated browser engine.".into());
        }
        Ok(self.send_request(|request_id| HostMsg::NavigatePreview { tab_id, request_id, spec }))
    }

    fn check_and_send_cdp(&mut self, tab_id: u64, method: String, params: serde_json::Value, session_id: Option<String>) -> Result<u64, String> {
        crate::policy::check_cdp(&method, &params, self.engine_policy())?;
        Ok(self.send_request(|request_id| HostMsg::CdpCall { tab_id, request_id, method, params, session_id }))
    }

    pub fn send_cdp(&mut self, tab_id: u64, method: impl Into<String>, params: serde_json::Value, session_id: Option<String>) -> Result<u64, String> {
        self.require_connected()?;
        if session_id.is_some() {
            return Err("DevTools CdpCall does not permit targeting a child sessionId.".into());
        }
        if self.tabs.iter().find(|t| t.id == tab_id).is_some_and(|t| crate::policy::extension_origin(&t.url)) {
            return Err("DevTools calls are not permitted on extension pages.".into());
        }
        self.check_and_send_cdp(tab_id, method.into(), params, None)
    }
}
