//! Styling (`backgroundColor`, `InsertCss` / `RemoveCss`), bidirectional messaging
//! (`PostMessage` / `Embeds.Message`), and screenshot capture (`CaptureAsync`) for plugin-owned
//! isolated web embeds.

#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use base64::Engine as _;
#[cfg(not(target_arch = "wasm32"))]
use opencode_plugin_runtime::js::json_into_data;
use opencode_plugin_runtime::js::{Completer, Data, HostCtx, JsResult, Val};
use opencode_plugin_spec::ColorSpec;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;

#[cfg(not(target_arch = "wasm32"))]
use super::EVAL_TIMEOUT;
#[cfg(not(target_arch = "wasm32"))]
use super::host::EmbedsHost;
#[cfg(not(target_arch = "wasm32"))]
use super::machine::{
    BridgeWaitEvent, BridgeWaitPoll, DrainMode, EmbedPhase, InboundEmbedMessage, PendingEmbedCdp,
    PendingEmbedCdpKind, PluginEmbeds,
};

/// Maximum CSS bytes for a single `InsertCss` or `opts.css` stylesheet (256 KiB).
pub const MAX_EMBED_CSS_BYTES: usize = 256 * 1024;
/// Maximum combined CSS bytes across all stylesheets on one embed (1 MiB).
pub const MAX_TOTAL_CSS_BYTES_PER_EMBED: usize = 1024 * 1024;
/// Maximum concurrent stylesheets tracked per embed.
pub const MAX_CSS_PER_EMBED: usize = 64;
/// Maximum serialized JSON payload for `Embeds:PostMessage` (1 MiB).
pub const MAX_EMBED_MSG_BYTES: usize = 1024 * 1024;
/// Maximum queued outbound messages buffered while an embed is still loading.
pub const MAX_PENDING_OUTBOUND_MSGS: usize = 32;
/// Maximum queued inbound `Embeds.Message` items retained before oldest eviction.
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_INBOUND_EMBED_MESSAGES: usize = 256;
/// Maximum raw base64 characters accepted from `Page.captureScreenshot` (16 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_CAPTURE_BASE64_BYTES: usize = 16 * 1024 * 1024;
/// Maximum decoded PNG bytes accepted from `Page.captureScreenshot` (12 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_CAPTURE_DECODED_BYTES: usize = 12 * 1024 * 1024;
/// Maximum screenshot side in pixels (matches Rune atlas cap).
#[cfg(not(target_arch = "wasm32"))]
const MAX_CAPTURE_SIDE: u32 = 8192;
/// Maximum decoded RGBA byte footprint for a captured screenshot (64 MiB).
#[cfg(not(target_arch = "wasm32"))]
const MAX_CAPTURE_PIXEL_BYTES: usize = 64 * 1024 * 1024;
/// Quiet safety deadline for an `awaitPromise` message wait (once per minute) so a silently
/// hibernated or crashed tab cannot wedge `in_flight` indefinitely without a `Loading` event.
#[cfg(not(target_arch = "wasm32"))]
const DRAIN_SAFETY_TIMEOUT: Duration = Duration::from_secs(60);

/// Resolves an embed's optional `ColorSpec` into a linear `rune::Color` for the active color scheme.
pub(super) fn resolve_bg_color(spec: ColorSpec, dark: bool) -> rune::Color {
    match spec {
        ColorSpec::Token(tok) => {
            opencode_plugin_runtime::theme::palette(tok.as_str(), dark)
                .unwrap_or_else(|| opencode_ui::palette::pal(dark).bg_base)
        }
        ColorSpec::Rgba(rgba) => opencode_plugin_runtime::theme::srgb_rgba8(rgba),
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn eval_fire_and_forget(host: &mut dyn EmbedsHost, tab_id: u64, expr: String) {
    if !host.has_live_sidecar() {
        return;
    }
    let params = serde_json::json!({ "expression": expr, "returnByValue": true });
    if let Ok(req_id) = host.send_cdp(tab_id, "Runtime.evaluate", params) {
        host.cancel_cdp(req_id);
    }
}

/// Injects or updates a scoped `<style data-opencode-embed-css="...">` tag inside embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispatch_insert_css(host: &mut dyn EmbedsHost, tab_id: u64, css_key: &str, css: &str) {
    const PREFIX: &[u8] = b"(() => {            const k = ";
    const MID: &[u8] = b";            const css = ";
    const SUFFIX: &[u8] = b";            let el = null;            for (const n of document.querySelectorAll('style[data-opencode-embed-css]')) {                if (n.getAttribute('data-opencode-embed-css') === k) { el = n; break; }            }            if (!el) {                el = document.createElement('style');                el.setAttribute('data-opencode-embed-css', k);                (document.head || document.documentElement).appendChild(el);            }            el.textContent = css;            return true;        })()";
    let mut buf = Vec::with_capacity(
        PREFIX.len() + MID.len() + SUFFIX.len() + css_key.len() + css.len() + 16,
    );
    buf.extend_from_slice(PREFIX);
    if serde_json::to_writer(&mut buf, css_key).is_err() {
        return;
    }
    buf.extend_from_slice(MID);
    if serde_json::to_writer(&mut buf, css).is_err() {
        return;
    }
    buf.extend_from_slice(SUFFIX);
    let Ok(expr) = String::from_utf8(buf) else { return };
    eval_fire_and_forget(host, tab_id, expr);
}

/// Removes a previously injected `<style data-opencode-embed-css="...">` tag from embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispatch_remove_css(host: &mut dyn EmbedsHost, tab_id: u64, css_key: &str) {
    const PREFIX: &[u8] = b"(() => {            const k = ";
    const SUFFIX: &[u8] = b";            for (const n of document.querySelectorAll('style[data-opencode-embed-css]')) {                if (n.getAttribute('data-opencode-embed-css') === k) n.remove();            }            return true;        })()";
    let mut buf = Vec::with_capacity(PREFIX.len() + SUFFIX.len() + css_key.len() + 8);
    buf.extend_from_slice(PREFIX);
    if serde_json::to_writer(&mut buf, css_key).is_err() {
        return;
    }
    buf.extend_from_slice(SUFFIX);
    let Ok(expr) = String::from_utf8(buf) else { return };
    eval_fire_and_forget(host, tab_id, expr);
}

/// Applies `opts.backgroundColor` to the embed document root to prevent Chromium's default white canvas.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispatch_background_color(host: &mut dyn EmbedsHost, tab_id: u64, color: ColorSpec) {
    const PREFIX: &[u8] = b"(() => {            const bg = ";
    const SUFFIX: &[u8] = b";            if (document.documentElement && !document.documentElement.style.backgroundColor) {                document.documentElement.style.backgroundColor = bg;            }            return true;        })()";
    let dark = host.dark_palette();
    let css = resolve_bg_color(color, dark).hex();
    let mut buf = Vec::with_capacity(PREFIX.len() + SUFFIX.len() + css.len() + 4);
    buf.extend_from_slice(PREFIX);
    if serde_json::to_writer(&mut buf, &css).is_err() {
        return;
    }
    buf.extend_from_slice(SUFFIX);
    let Ok(expr) = String::from_utf8(buf) else { return };
    eval_fire_and_forget(host, tab_id, expr);
}

/// Dispatches an `opencode:message` CustomEvent with JSON `detail` into embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn dispatch_post_message(host: &mut dyn EmbedsHost, tab_id: u64, payload_json: &str) {
    let expr = format!(
        "(() => {{            const detail = {payload_json};            window.dispatchEvent(new CustomEvent('opencode:message', {{ detail }}));            return true;        }})()"
    );
    eval_fire_and_forget(host, tab_id, expr);
}

/// Re-applies background color, tracked CSS sheets, message bridge, and queued outbound messages
/// once an embed document transitions to `Ready`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn sync_ready_embed(host: &mut dyn EmbedsHost, embed_id: &str) {
    // Check sidecar liveness BEFORE marking `synced_ready = true` or draining `pending_messages`
    // so an embed whose sidecar reconnects later does not lose initial CSS or queued messages.
    if !host.has_live_sidecar() {
        return;
    }
    let plan = {
        let embeds = host.embeds_mut();
        let Some(entry) = embeds.entries.get_mut(embed_id) else { return };
        let Some(tab_id) = entry.phase.tab_id() else { return };
        if !matches!(entry.phase, EmbedPhase::Ready { .. }) || entry.synced_ready {
            return;
        }
        entry.synced_ready = true;
        entry.bridge_wait.step(BridgeWaitEvent::Synced);
        let bg = entry.background_color;
        let css: Vec<(String, String)> = entry.injected_css.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let msgs = std::mem::take(&mut entry.pending_messages);
        (tab_id, bg, css, msgs)
    };
    let (tab_id, bg, css, msgs) = plan;
    if let Some(color) = bg {
        dispatch_background_color(host, tab_id, color);
    }
    for (k, v) in &css {
        dispatch_insert_css(host, tab_id, k, v);
    }
    eval_fire_and_forget(host, tab_id, BRIDGE_INSTALL_JS.to_owned());
    for payload in &msgs {
        dispatch_post_message(host, tab_id, payload);
    }
}

#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_INSTALL_JS: &str = "(() => {    if (!window.__opencodeBridge) {        const q = [];        let bytes = 0;        const MAX_TOTAL = 1048576;        let bridge;        const drain = () => {            const out = q.splice(0, 64);            bytes = 0;            for (const s of q) bytes += s.length;            return out;        };        const post = (p) => {            try {                const s = JSON.stringify(p);                if (typeof s !== 'string' || s.length > MAX_TOTAL) return;                while ((q.length >= 64 || bytes + s.length > MAX_TOTAL) && q.length > 0) {                    bytes -= q.shift().length;                }                q.push(s);                bytes += s.length;                if (bridge.waiter) {                    const w = bridge.waiter;                    bridge.waiter = null;                    if (typeof w === 'function') w(drain());                }            } catch (_) {}        };        const wait = () => {            if (bridge.waiter) {                const w = bridge.waiter;                bridge.waiter = null;                if (typeof w === 'function') w([]);            }            if (q.length > 0) return drain();            return new Promise((resolve) => { bridge.waiter = resolve; });        };        bridge = { q, post, drain, wait, waiter: null };        window.__opencodeBridge = bridge;        window.opencode = Object.assign(window.opencode || {}, { postMessage: post });        window.addEventListener('opencode:send', (e) => post(e.detail));    }    return true;})()";

#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_WAIT_JS: &str = "(() => {    const b = window.__opencodeBridge;    return (b && typeof b.wait === 'function') ? b.wait() : null;})()";

#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_CANCEL_JS: &str = "(() => {    const b = window.__opencodeBridge;    if (b && b.waiter) {        const w = b.waiter;        b.waiter = null;        if (typeof w === 'function') w([]);    }    return true;})()";

/// Flushes buffered inbound messages once subscribed, cancels in-flight waits on mounted
/// unsubscribed embeds (clearing `bridge.waiter` so subsequent posts remain queued in JS), and
/// arms an event-driven `awaitPromise` CDP wait for mounted, synced `Ready` embeds whose owning
/// plugin VM is subscribed to `Embeds.Message`. Returns `(flushed_messages, next_wake)`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn poll_message_bridges(host: &mut dyn EmbedsHost, now: Instant) -> (bool, Option<Instant>) {
    let to_flush: Vec<String> = {
        let host_ref: &dyn EmbedsHost = host;
        let embeds = host_ref.embeds();
        embeds
            .entries
            .iter()
            .filter(|(_, e)| {
                !e.pending_inbound.is_empty()
                    && matches!(e.phase, EmbedPhase::Ready { .. })
                    && has_message_listener(host_ref, embeds, &e.plugin_id, e.vm_id)
            })
            .map(|(id, _)| id.clone())
            .collect()
    };
    let mut flushed = false;
    if !to_flush.is_empty() {
        let embeds = host.embeds_mut();
        for id in to_flush {
            let Some(entry) = embeds.entries.get_mut(&id) else { continue };
            let (plugin_id, vm_id) = (entry.plugin_id.clone(), entry.vm_id);
            let buffered: Vec<Data> = entry.pending_inbound.drain_all().collect();
            for payload in buffered {
                push_inbound(&mut embeds.inbound_messages, &plugin_id, vm_id, &id, payload);
                flushed = true;
            }
        }
    }
    if !host.has_live_sidecar() {
        return (flushed, None);
    }
    let mounted = host.active_mounted_tab_ids();
    if mounted.is_empty() {
        return (flushed, None);
    }
    let mut to_cancel: Vec<(u64, u64)> = Vec::new();
    let mut due: Vec<(String, u64, bool)> = Vec::new();
    let mut next_wake: Option<Instant> = None;
    {
        let host_ref: &dyn EmbedsHost = host;
        let embeds = host_ref.embeds();
        for (&req_id, pending) in &embeds.pending_cdp {
            if !matches!(pending.kind, PendingEmbedCdpKind::DrainMessages(DrainMode::Awaiting))
                || !mounted.contains(&pending.tab_id)
            {
                continue;
            }
            let subscribed = embeds.entries.get(&pending.embed_id).is_some_and(|e| {
                has_message_listener(host_ref, embeds, &e.plugin_id, e.vm_id)
            });
            if !subscribed {
                to_cancel.push((req_id, pending.tab_id));
            }
        }
        for (id, entry) in &embeds.entries {
            let EmbedPhase::Ready { tab_id, .. } = &entry.phase else { continue };
            if !entry.synced_ready || !mounted.contains(tab_id) {
                continue;
            }
            if !has_message_listener(host_ref, embeds, &entry.plugin_id, entry.vm_id) {
                continue;
            }
            let in_flight = embeds.pending_cdp.values().any(|p| {
                p.tab_id == *tab_id && matches!(p.kind, PendingEmbedCdpKind::DrainMessages(_))
            });
            if in_flight {
                continue;
            }
            match entry.bridge_wait.poll(now) {
                BridgeWaitPoll::Idle => {}
                BridgeWaitPoll::Arm { reinstall } => due.push((id.clone(), *tab_id, reinstall)),
                BridgeWaitPoll::WakeAt(at) => {
                    next_wake = Some(next_wake.map_or(at, |cur| cur.min(at)));
                }
            }
        }
    }
    for (req_id, tab_id) in to_cancel {
        begin_cancel_drain(host, req_id, tab_id, now);
    }
    for (embed_id, tab_id, reinstall) in due {
        if reinstall {
            eval_fire_and_forget(host, tab_id, BRIDGE_INSTALL_JS.to_owned());
        }
        let params = serde_json::json!({ "expression": BRIDGE_WAIT_JS, "returnByValue": true, "awaitPromise": true });
        match host.send_cdp(tab_id, "Runtime.evaluate", params) {
            Ok(req_id) => {
                host.embeds_mut().pending_cdp.insert(
                    req_id,
                    PendingEmbedCdp {
                        embed_id,
                        tab_id,
                        deadline: now + DRAIN_SAFETY_TIMEOUT,
                        kind: PendingEmbedCdpKind::DrainMessages(DrainMode::Awaiting),
                    },
                );
            }
            Err(_) => {
                let still_ready = host.has_live_sidecar();
                if let Some(entry) = host.embeds_mut().entries.get_mut(&embed_id) {
                    entry.bridge_wait.step(BridgeWaitEvent::Failed { now, still_ready });
                    if let BridgeWaitPoll::WakeAt(until) = entry.bridge_wait.poll(now) {
                        next_wake = Some(next_wake.map_or(until, |cur| cur.min(until)));
                    }
                }
            }
        }
    }
    (flushed, next_wake)
}

/// Sends `BRIDGE_CANCEL_JS` to clear the in-page waiter and transitions `req_id` to
/// `DrainMode::Cancelling` with an `EVAL_TIMEOUT` grace period so any racing in-flight message
/// arrives cleanly instead of being discarded by `cancel_cdp`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn begin_cancel_drain(host: &mut dyn EmbedsHost, req_id: u64, tab_id: u64, now: Instant) {
    eval_fire_and_forget(host, tab_id, BRIDGE_CANCEL_JS.to_owned());
    if let Some(pending) = host.embeds_mut().pending_cdp.get_mut(&req_id) {
        pending.kind = PendingEmbedCdpKind::DrainMessages(DrainMode::Cancelling);
        pending.deadline = now + EVAL_TIMEOUT;
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn has_message_listener(
    host: &dyn EmbedsHost,
    embeds: &PluginEmbeds,
    plugin_id: &str,
    vm_id: Option<u64>,
) -> bool {
    let Some(vm) = vm_id else { return false };
    let count = embeds
        .message_listeners
        .borrow()
        .iter()
        .find(|((p, v), _)| &**p == plugin_id && *v == vm)
        .map_or(0, |(_, c)| *c);
    if count == 0 {
        return false;
    }
    host.has_vm_live(plugin_id, Some(vm))
}

/// Outcome of a settled `BRIDGE_WAIT_JS` `Runtime.evaluate` CDP request.
#[cfg(not(target_arch = "wasm32"))]
pub(super) enum BridgeReply {
    /// One or more decoded inbound `Embeds.Message` payloads paired with serialized UTF-8 lengths.
    Messages(Vec<(usize, Data)>),
    /// Empty decoded batch: `had_raw == false` for `[]` (expected when `BRIDGE_CANCEL_JS` cancels
    /// a wait; unexpected while `Awaiting`), `had_raw == true` when a non-empty JSON array had
    /// every item dropped by decoding or the UTF-8 byte budget.
    Empty { had_raw: bool },
    /// `window.__opencodeBridge.wait` was absent (`null` sentinel).
    Missing,
    /// CDP/JS error (e.g. execution context destroyed on navigation) or non-array result.
    Error,
}

/// Decodes the reply returned by `BRIDGE_WAIT_JS`, distinguishing an empty array, a filtered-empty
/// non-empty array, a missing-bridge `null` sentinel, and CDP/JS errors from a non-empty JSON
/// string array, while enforcing a cumulative byte budget so a hostile page cannot flood host RAM.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn decode_drained_messages(reply: Result<serde_json::Value, serde_json::Value>) -> BridgeReply {
    let Ok(v) = reply else { return BridgeReply::Error };
    if v.get("exceptionDetails").is_some() {
        return BridgeReply::Error;
    }
    let Some(val) = v.get("result").and_then(|r| r.get("value")) else {
        return BridgeReply::Error;
    };
    if val.is_null() {
        return BridgeReply::Missing;
    }
    let Some(arr) = val.as_array() else {
        return BridgeReply::Error;
    };
    if arr.is_empty() {
        return BridgeReply::Empty { had_raw: false };
    }
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for item in arr.iter().take(64) {
        let Some(raw) = item.as_str() else { continue };
        if raw.len() > MAX_EMBED_MSG_BYTES || total_bytes.saturating_add(raw.len()) > MAX_EMBED_MSG_BYTES {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
            total_bytes = total_bytes.saturating_add(raw.len());
            out.push((raw.len(), json_into_data(parsed)));
        }
    }
    if out.is_empty() { BridgeReply::Empty { had_raw: true } } else { BridgeReply::Messages(out) }
}

#[cfg(not(target_arch = "wasm32"))]
fn push_inbound(
    inbound: &mut Vec<InboundEmbedMessage>,
    plugin_id: &Rc<str>,
    vm_id: Option<u64>,
    embed_id: &str,
    payload: Data,
) {
    if inbound.len() >= MAX_INBOUND_EMBED_MESSAGES {
        inbound.remove(0);
    }
    inbound.push((plugin_id.clone(), vm_id, embed_id.to_owned(), payload));
}

#[cfg(not(target_arch = "wasm32"))]
pub(super) fn has_listener_for_embed(host: &dyn EmbedsHost, embed_id: &str) -> bool {
    let embeds = host.embeds();
    embeds
        .entries
        .get(embed_id)
        .is_some_and(|e| has_message_listener(host, embeds, &e.plugin_id, e.vm_id))
}

/// Queues decoded inbound messages for VM delivery when the owning plugin VM has an active
/// `Embeds.Message` listener (flushing any previously buffered items first in FIFO order), or
/// buffers them on the embed while unsubscribed so a reconnect does not lose in-flight messages.
/// Drops stale replies whenever the embed is no longer synced `Ready` on the matching live tab.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn deliver_or_buffer_messages(
    host: &mut dyn EmbedsHost,
    embed_id: &str,
    tab_id: u64,
    msgs: Vec<(usize, Data)>,
) -> bool {
    let subscribed = {
        let host_ref: &dyn EmbedsHost = host;
        let embeds = host_ref.embeds();
        let Some(entry) = embeds.entries.get(embed_id) else { return false };
        if !matches!(entry.phase, EmbedPhase::Ready { tab_id: cur, .. } if cur == tab_id)
            || !entry.synced_ready
            || !host_ref.has_tab(tab_id)
        {
            return false;
        }
        has_message_listener(host_ref, embeds, &entry.plugin_id, entry.vm_id)
    };
    let embeds = host.embeds_mut();
    let Some(entry) = embeds.entries.get_mut(embed_id) else { return false };
    entry.bridge_wait.step(BridgeWaitEvent::Messages);
    if !subscribed {
        for (len, payload) in msgs {
            entry.pending_inbound.push(len, payload);
        }
        return false;
    }
    let (plugin_id, vm_id) = (entry.plugin_id.clone(), entry.vm_id);
    let buffered: Vec<Data> = if entry.pending_inbound.is_empty() {
        Vec::new()
    } else {
        entry.pending_inbound.drain_all().collect()
    };
    let mut delivered = false;
    for payload in buffered {
        push_inbound(&mut embeds.inbound_messages, &plugin_id, vm_id, embed_id, payload);
        delivered = true;
    }
    for (_, payload) in msgs {
        push_inbound(&mut embeds.inbound_messages, &plugin_id, vm_id, embed_id, payload);
        delivered = true;
    }
    delivered
}

const EMBED_MESSAGE_PROXY_JS: &str = r#"
return (function(sig, delta) {
  return {
    Connect(fn) {
      const conn = sig.Connect(fn);
      delta(1);
      let alive = true;
      return {
        get Connected() { return alive && conn.Connected; },
        Disconnect() {
          if (alive) {
            alive = false;
            delta(-1);
            conn.Disconnect();
          }
        },
      };
    },
    Once(fn) {
      let alive = true;
      const conn = sig.Once(function(...args) {
        if (alive) {
          alive = false;
          delta(-1);
        }
        return fn(...args);
      });
      delta(1);
      return {
        get Connected() { return alive && conn.Connected; },
        Disconnect() {
          if (alive) {
            alive = false;
            delta(-1);
            conn.Disconnect();
          }
        },
      };
    },
    Wait() {
      delta(1);
      return sig.Wait().then(
        function(v) { delta(-1); return v; },
        function(e) { delta(-1); throw e; }
      );
    },
  };
});
"#;

/// Wraps a raw `Embeds.Message` signal in the listener-counting proxy so the host arms the JS
/// bridge wait ONLY while at least one listener is actively connected.
pub(super) fn wrap_message_signal(
    ctx: &mut HostCtx<'_>,
    raw_msg_sig: Val,
    on_msg_delta: Val,
) -> JsResult<Val> {
    opencode_plugin_runtime::chunk::eval_call(
        ctx,
        "=Embeds.Message",
        EMBED_MESSAGE_PROXY_JS,
        &[raw_msg_sig, on_msg_delta],
    )
}

/// Applies a listener-count delta for `(plugin_id, vm)` on the tracked `Embeds.Message` signal.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn update_message_listeners(
    host: &dyn EmbedsHost,
    plugin_id: Rc<str>,
    vm: u64,
    delta: i64,
) {
    let mut map = host.embeds().message_listeners.borrow_mut();
    let key = (plugin_id, vm);
    let mut became_active = false;
    let mut became_inactive = false;
    if delta > 0 {
        let count = map.entry(key).or_insert(0);
        became_active = *count == 0;
        *count += delta as usize;
    } else if delta < 0
        && let Some(c) = map.get_mut(&key)
    {
        *c = c.saturating_sub(delta.unsigned_abs() as usize);
        if *c == 0 {
            map.remove(&key);
            became_inactive = true;
        }
    }
    drop(map);
    let embeds = host.embeds_untracked();
    let wake_arm = became_active && !embeds.entries.is_empty();
    let wake_cancel = became_inactive
        && embeds
            .pending_cdp
            .values()
            .any(|p| matches!(p.kind, PendingEmbedCdpKind::DrainMessages(DrainMode::Awaiting)));
    if wake_arm || wake_cancel {
        host.wake_untracked();
    }
}

/// Drains all inbound `Embeds.Message` payloads queued for delivery to plugin VMs.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn take_messages(
    host: &mut dyn EmbedsHost,
) -> Vec<(Rc<str>, Option<u64>, String, Data)> {
    if host.embeds_untracked().inbound_messages.is_empty() {
        return Vec::new();
    }
    std::mem::take(&mut host.embeds_mut().inbound_messages)
}

/// Starts a `Page.captureScreenshot` CDP request for `embed_id` on `host`.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn start_capture(
    host: &mut dyn EmbedsHost,
    plugin_id: String,
    vm_id: Option<u64>,
    embed_id: String,
    done: Completer,
) {
    let Some(tab_id) = host
        .embeds()
        .get_owned(&plugin_id, &embed_id)
        .and_then(|e| e.phase.tab_id())
    else {
        return done.complete(Data::Nil);
    };
    if !host.has_live_sidecar() {
        return done.complete(Data::Nil);
    }
    host.freeze_tab(tab_id, false);
    let params = serde_json::json!({ "format": "png" });
    match host.send_cdp(tab_id, "Page.captureScreenshot", params) {
        Ok(req_id) => {
            host.embeds_mut().pending_cdp.insert(
                req_id,
                PendingEmbedCdp {
                    embed_id,
                    tab_id,
                    deadline: Instant::now() + EVAL_TIMEOUT,
                    kind: PendingEmbedCdpKind::Capture {
                        plugin_id: Rc::from(plugin_id),
                        vm_id,
                        done,
                    },
                },
            );
        }
        Err(_) => {
            host.sync_visible_browser_tabs();
            done.complete(Data::Nil);
        }
    }
}

/// Ensures a `CaptureAsync` completer resolves to `Nil` if the worker or callback drops early.
#[cfg(not(target_arch = "wasm32"))]
struct CaptureCompleter(Option<Completer>);

#[cfg(not(target_arch = "wasm32"))]
impl CaptureCompleter {
    fn complete(mut self, value: Data) {
        if let Some(done) = self.0.take() {
            done.complete(value);
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
impl Drop for CaptureCompleter {
    fn drop(&mut self) {
        if let Some(done) = self.0.take() {
            done.complete(Data::Nil);
        }
    }
}

/// Finishes an in-flight `Embeds:CaptureAsync` CDP screenshot reply, validating liveness and
/// decoded pixel bounds before storing in the plugin's `Images` store.
#[cfg(not(target_arch = "wasm32"))]
pub(super) fn finish_capture(
    host: &mut dyn EmbedsHost,
    plugin_id: &Rc<str>,
    vm_id: Option<u64>,
    reply: Result<serde_json::Value, serde_json::Value>,
    done: Completer,
) {
    // Re-evaluate tab freeze policy so an offscreen embed unfrozen for capture refreezes promptly.
    host.sync_visible_browser_tabs();
    if !host.has_vm_live(plugin_id, vm_id) {
        done.complete(Data::Nil);
        return;
    }
    let Ok(mut val) = reply else {
        done.complete(Data::Nil);
        return;
    };
    let Some(serde_json::Value::String(b64)) = val.as_object_mut().and_then(|m| m.remove("data")) else {
        done.complete(Data::Nil);
        return;
    };
    if b64.is_empty() || b64.len() > MAX_CAPTURE_BASE64_BYTES {
        done.complete(Data::Nil);
        return;
    }
    let plugin_id = plugin_id.to_string();
    let deliver = host.deliverer();
    let mut done = CaptureCompleter(Some(done));
    opencode_plugin_runtime::tasks::run(move || {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) else {
            return;
        };
        if bytes.is_empty() || bytes.len() > MAX_CAPTURE_DECODED_BYTES || !has_valid_png_dimensions(&bytes) {
            return;
        }
        let handoff = CaptureCompleter(done.0.take());
        deliver(Box::new(move |host, _| {
            if !host.has_vm_live(&plugin_id, vm_id) {
                return;
            }
            let img_id = host.add_plugin_image(&plugin_id, vm_id, &bytes);
            handoff.complete(if img_id != 0 { Data::Integer(i64::from(img_id)) } else { Data::Nil });
        }));
    });
}

/// Inspects a PNG IHDR header to ensure dimensions stay within atlas and pixel-byte caps.
#[cfg(not(target_arch = "wasm32"))]
fn has_valid_png_dimensions(bytes: &[u8]) -> bool {
    const PNG_SIG: [u8; 8] = [137, 80, 78, 71, 13, 10, 26, 10];
    if bytes.len() < 24 || bytes[..8] != PNG_SIG || &bytes[12..16] != b"IHDR" {
        return false;
    }
    let w = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
    let h = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
    if w == 0 || h == 0 || w > MAX_CAPTURE_SIDE || h > MAX_CAPTURE_SIDE {
        return false;
    }
    (w as usize)
        .checked_mul(h as usize)
        .and_then(|n| n.checked_mul(4))
        .is_some_and(|px| px <= MAX_CAPTURE_PIXEL_BYTES)
}
