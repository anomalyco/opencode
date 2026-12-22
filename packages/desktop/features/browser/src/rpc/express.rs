//! An agent's browser command, started the turn the server announces it. The window's stream
//! events wait for its next frame (`launch::inbox_waker`), 5 ms median and 12 ms at p90 as
//! measured, per command; the command frames also come to their own subscription here, woken by
//! the browser's quiet waker (`launch::browser_waker`). The frame's poll sees each again
//! (`on_control_event`), where the attachment ignores a request it already took, as it ignores
//! the server's replays. A cancel comes this way too, so it never overtakes its command, nor a
//! command the cleanup of one cancelled before it.

use super::super::host::BrowserRpcHost;

/// Drops any live express control-event subscription when browser RPC deactivates.
pub(super) fn clear(s: &mut dyn BrowserRpcHost) {
    s.clear_express_subscription();
}

/// The browser's quiet poll: starts (or cancels) the commands the window's server announced since
/// the last, in order, subscribing on the first poll after the window joins a server (or moves to another).
pub fn poll(s: &mut dyn BrowserRpcHost) {
    if !s.is_live() || !s.browser_rpc_enabled() {
        clear(s);
        return;
    }
    let Some(frames) = s.poll_express_frames() else {
        return;
    };
    let active = s.active_server();
    if frames.is_empty() {
        return;
    }
    let key = active.clone();
    for data in &frames {
        super::on_control_event(s, &key, data);
    }
}
