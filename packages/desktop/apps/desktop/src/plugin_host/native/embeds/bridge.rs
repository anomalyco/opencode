//! Styling (`backgroundColor`, `InsertCss` / `RemoveCss`), bidirectional messaging
//! (`PostMessage` / `Embeds.Message`), and screenshot capture (`CaptureAsync`) for plugin-owned
//! isolated web embeds.

#[cfg(not(target_arch = "wasm32"))]
use std::rc::Rc;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Duration;

#[cfg(not(target_arch = "wasm32"))]
use base64::Engine as _;
use mlua::{Lua, MultiValue, Value};
use opencode_plugin_spec::ColorSpec;
#[cfg(not(target_arch = "wasm32"))]
use rune::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use rune::Tx;
use rune_luau::{Completer, Data};

#[cfg(not(target_arch = "wasm32"))]
use super::EVAL_TIMEOUT;
#[cfg(not(target_arch = "wasm32"))]
use super::machine::{EMBEDS, EmbedPhase, PendingEmbedCdp, PendingEmbedCdpKind};
#[cfg(not(target_arch = "wasm32"))]
use super::poll::active_mounted_tab_ids;
#[cfg(not(target_arch = "wasm32"))]
use super::{caller_identity, defer_to_owner};
#[cfg(not(target_arch = "wasm32"))]
use crate::plugin_host::services::{json_to_data, with_app};
use crate::App;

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
/// Polling cadence for draining `window.opencode.postMessage` when a plugin listens to `Embeds.Message`.
#[cfg(not(target_arch = "wasm32"))]
const MSG_POLL_INTERVAL: Duration = Duration::from_millis(100);

/// Resolves an embed's optional `ColorSpec` into a `rune::Color` for the active color scheme.
pub fn resolve_bg_color(spec: ColorSpec, dark: bool) -> rune::Color {
    match spec {
        ColorSpec::Token(tok) => {
            crate::plugin_host::vm::palette(tok.as_str(), dark).unwrap_or_else(|| crate::palette::pal(dark).bg_base)
        }
        ColorSpec::Rgba([r, g, b, a]) => rune::Color {
            r: f32::from(r) / 255.0,
            g: f32::from(g) / 255.0,
            b: f32::from(b) / 255.0,
            a: f32::from(a) / 255.0,
        },
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn color_to_css(c: rune::Color) -> String {
    let byte = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
    format!("#{:02x}{:02x}{:02x}{:02x}", byte(c.r), byte(c.g), byte(c.b), byte(c.a))
}

#[cfg(not(target_arch = "wasm32"))]
fn eval_fire_and_forget(app: &mut App, tab_id: u64, expr: String) {
    if !app.workspace_panes.browser.host.has_live_sidecar() {
        return;
    }
    let params = serde_json::json!({ "expression": expr, "returnByValue": true });
    app.workspace_panes.browser.host.send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None).ok();
}

/// Injects or updates a scoped `<style data-opencode-embed-css="...">` tag inside embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispatch_insert_css(app: &mut App, tab_id: u64, css_key: &str, css: &str) {
    let (Ok(key_js), Ok(css_js)) = (serde_json::to_string(css_key), serde_json::to_string(css)) else {
        return;
    };
    let expr = format!(
        "(() => {{            const k = {key_js};            const css = {css_js};            let el = null;            for (const n of document.querySelectorAll('style[data-opencode-embed-css]')) {{                if (n.getAttribute('data-opencode-embed-css') === k) {{ el = n; break; }}            }}            if (!el) {{                el = document.createElement('style');                el.setAttribute('data-opencode-embed-css', k);                (document.head || document.documentElement).appendChild(el);            }}            el.textContent = css;            return true;        }})()"
    );
    eval_fire_and_forget(app, tab_id, expr);
}

/// Removes a previously injected `<style data-opencode-embed-css="...">` tag from embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispatch_remove_css(app: &mut App, tab_id: u64, css_key: &str) {
    let Ok(key_js) = serde_json::to_string(css_key) else { return };
    let expr = format!(
        "(() => {{            const k = {key_js};            for (const n of document.querySelectorAll('style[data-opencode-embed-css]')) {{                if (n.getAttribute('data-opencode-embed-css') === k) n.remove();            }}            return true;        }})()"
    );
    eval_fire_and_forget(app, tab_id, expr);
}

/// Applies `opts.backgroundColor` to the embed document root to prevent Chromium's default white canvas.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispatch_background_color(app: &mut App, tab_id: u64, color: ColorSpec) {
    let dark = app.plugins.dark.get();
    let css = color_to_css(resolve_bg_color(color, dark));
    let Ok(css_js) = serde_json::to_string(&css) else { return };
    let expr = format!(
        "(() => {{            const bg = {css_js};            if (document.documentElement && !document.documentElement.style.backgroundColor) {{                document.documentElement.style.backgroundColor = bg;            }}            return true;        }})()"
    );
    eval_fire_and_forget(app, tab_id, expr);
}

/// Dispatches an `opencode:message` CustomEvent with JSON `detail` into embed tab `tab_id`.
#[cfg(not(target_arch = "wasm32"))]
pub fn dispatch_post_message(app: &mut App, tab_id: u64, payload_json: &str) {
    let expr = format!(
        "(() => {{            const detail = {payload_json};            window.dispatchEvent(new CustomEvent('opencode:message', {{ detail }}));            return true;        }})()"
    );
    eval_fire_and_forget(app, tab_id, expr);
}

/// Re-applies background color, tracked CSS sheets, message bridge, and queued outbound messages
/// once an embed document transitions to `Ready`.
#[cfg(not(target_arch = "wasm32"))]
pub fn sync_ready_embed(app: &mut App, embed_id: &str) {
    // Check sidecar liveness BEFORE marking `synced_ready = true` or draining `pending_messages`
    // so an embed whose sidecar reconnects later does not lose initial CSS or queued messages.
    if !app.workspace_panes.browser.host.has_live_sidecar() {
        return;
    }
    let plan = {
        let embeds = app.kernel.slots.get_mut(&EMBEDS);
        let Some(entry) = embeds.entries.get_mut(embed_id) else { return };
        let Some(tab_id) = entry.phase.tab_id() else { return };
        if !matches!(entry.phase, EmbedPhase::Ready { .. }) || entry.synced_ready {
            return;
        }
        entry.synced_ready = true;
        let bg = entry.background_color;
        let css: Vec<(String, String)> = entry.injected_css.iter().map(|(k, v)| (k.clone(), v.clone())).collect();
        let msgs = std::mem::take(&mut entry.pending_messages);
        (tab_id, bg, css, msgs)
    };
    let (tab_id, bg, css, msgs) = plan;
    if let Some(color) = bg {
        dispatch_background_color(app, tab_id, color);
    }
    for (k, v) in &css {
        dispatch_insert_css(app, tab_id, k, v);
    }
    eval_fire_and_forget(app, tab_id, BRIDGE_INSTALL_JS.to_owned());
    for payload in &msgs {
        dispatch_post_message(app, tab_id, payload);
    }
}

#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_INSTALL_JS: &str = "(() => {    if (!window.__opencodeBridge) {        const q = [];        let bytes = 0;        const MAX_TOTAL = 1048576;        const post = (p) => {            try {                const s = JSON.stringify(p);                if (typeof s !== 'string' || s.length > MAX_TOTAL) return;                while ((q.length >= 64 || bytes + s.length > MAX_TOTAL) && q.length > 0) {                    bytes -= q.shift().length;                }                q.push(s);                bytes += s.length;            } catch (_) {}        };        const drain = () => {            const out = q.splice(0, 64);            bytes = 0;            for (const s of q) bytes += s.length;            return out;        };        window.__opencodeBridge = { q, post, drain };        window.opencode = Object.assign(window.opencode || {}, { postMessage: post });        window.addEventListener('opencode:send', (e) => post(e.detail));    }    return true;})()";

#[cfg(not(target_arch = "wasm32"))]
const BRIDGE_DRAIN_JS: &str = "(() => {    if (!window.__opencodeBridge) {        const q = [];        let bytes = 0;        const MAX_TOTAL = 1048576;        const post = (p) => {            try {                const s = JSON.stringify(p);                if (typeof s !== 'string' || s.length > MAX_TOTAL) return;                while ((q.length >= 64 || bytes + s.length > MAX_TOTAL) && q.length > 0) {                    bytes -= q.shift().length;                }                q.push(s);                bytes += s.length;            } catch (_) {}        };        const drain = () => {            const out = q.splice(0, 64);            bytes = 0;            for (const s of q) bytes += s.length;            return out;        };        window.__opencodeBridge = { q, post, drain };        window.opencode = Object.assign(window.opencode || {}, { postMessage: post });        window.addEventListener('opencode:send', (e) => post(e.detail));        return [];    }    return window.__opencodeBridge.drain ? window.__opencodeBridge.drain() : window.__opencodeBridge.q.splice(0, 64);})()";

/// Polls the in-page message bridge ONLY for mounted `Ready` embeds whose owning plugin VM has
/// subscribed to `Embeds.Message`. Zero timers or CDP traffic when unused.
#[cfg(not(target_arch = "wasm32"))]
pub fn poll_message_bridges(app: &mut App, now: Instant, tx: &mut Tx) {
    if !app.workspace_panes.browser.host.has_live_sidecar() {
        return;
    }
    let mounted = active_mounted_tab_ids(app);
    if mounted.is_empty() {
        return;
    }
    let mut due: Vec<(String, u64)> = Vec::new();
    let mut next_wake: Option<Instant> = None;
    {
        let embeds = app.kernel.slots.get(&EMBEDS);
        for (id, entry) in &embeds.entries {
            let EmbedPhase::Ready { tab_id, .. } = &entry.phase else { continue };
            if !mounted.contains(tab_id) {
                continue;
            }
            if !has_message_listener(app, &entry.plugin_id, entry.vm_id) {
                continue;
            }
            let in_flight = embeds
                .pending_cdp
                .values()
                .any(|p| p.tab_id == *tab_id && matches!(p.kind, PendingEmbedCdpKind::DrainMessages));
            if in_flight {
                continue;
            }
            let next_at = entry.next_msg_poll.unwrap_or(now);
            if next_at <= now {
                due.push((id.clone(), *tab_id));
            } else {
                next_wake = Some(next_wake.map_or(next_at, |cur| cur.min(next_at)));
            }
        }
    }
    for (embed_id, tab_id) in due {
        let params = serde_json::json!({ "expression": BRIDGE_DRAIN_JS, "returnByValue": true });
        if let Ok(req_id) = app
            .workspace_panes
            .browser
            .host
            .send_cdp(tab_id, "Runtime.evaluate".to_owned(), params, None)
        {
            let embeds = app.kernel.slots.get_mut(&EMBEDS);
            let next_at = now + MSG_POLL_INTERVAL;
            if let Some(entry) = embeds.entries.get_mut(&embed_id) {
                entry.next_msg_poll = Some(next_at);
            }
            embeds.pending_cdp.insert(
                req_id,
                PendingEmbedCdp {
                    embed_id,
                    tab_id,
                    deadline: now + EVAL_TIMEOUT,
                    kind: PendingEmbedCdpKind::DrainMessages,
                },
            );
            next_wake = Some(next_wake.map_or(next_at, |cur| cur.min(next_at)));
        }
    }
    if let Some(when) = next_wake {
        tx.wake_after(when.saturating_duration_since(now).max(Duration::from_millis(25)));
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn has_message_listener(app: &App, plugin_id: &str, vm_id: Option<u64>) -> bool {
    let Some(vm) = vm_id else { return false };
    let count = app
        .kernel
        .slots
        .get(&EMBEDS)
        .message_listeners
        .borrow()
        .iter()
        .find(|((p, v), _)| &**p == plugin_id && *v == vm)
        .map_or(0, |(_, c)| *c);
    if count == 0 {
        return false;
    }
    app.plugins.list.iter().any(|pl| {
        &*pl.half.id == plugin_id
            && pl.running()
            && pl.script().and_then(|sc| sc.vm_id()) == Some(vm)
    })
}

/// Decodes the JSON string array returned by `BRIDGE_DRAIN_JS` into `Vec<Data>`, enforcing
/// a cumulative byte budget so a hostile page cannot flood host RAM in a single drain.
#[cfg(not(target_arch = "wasm32"))]
pub fn decode_drained_messages(reply: Result<serde_json::Value, serde_json::Value>) -> Vec<Data> {
    let Ok(v) = reply else { return Vec::new() };
    let Some(arr) = v.get("result").and_then(|r| r.get("value")).and_then(serde_json::Value::as_array) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    let mut total_bytes = 0usize;
    for item in arr.iter().take(64) {
        let Some(raw) = item.as_str() else { continue };
        if raw.len() > MAX_EMBED_MSG_BYTES || total_bytes.saturating_add(raw.len()) > MAX_EMBED_MSG_BYTES {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<serde_json::Value>(raw) {
            total_bytes = total_bytes.saturating_add(raw.len());
            out.push(json_to_data(&parsed));
        }
    }
    out
}

/// Builds the tracked `Embeds.Message` signal proxy so the host polls the JS bridge ONLY
/// while at least one listener is actively connected to this VM's `Embeds.Message` signal.
pub fn build_message_signal(lua: &Lua, vmx: &std::rc::Rc<crate::plugin_host::vm::Vmx>) -> mlua::Result<Value> {
    let p_track = vmx.half.id.clone();
    let vm_track = vmx.vm.clone();
    let on_msg_delta = lua.create_function(move |_, delta: i64| {
        let vm = vm_track.get();
        if vm != 0 {
            crate::plugin_host::cx::with_app(|app| {
                let mut map = app.kernel.slots.get(&super::machine::EMBEDS).message_listeners.borrow_mut();
                let key = (p_track.clone(), vm);
                if delta > 0 {
                    *map.entry(key).or_insert(0) += delta as usize;
                } else if delta < 0
                    && let Some(c) = map.get_mut(&key)
                {
                    *c = c.saturating_sub(delta.unsigned_abs() as usize);
                    if *c == 0 {
                        map.remove(&key);
                    }
                }
            });
        }
        Ok(())
    })?;
    let raw_msg_sig = crate::plugin_host::services::signal(lua, vmx, "Embeds.Message")?;
    opencode_plugin_runtime::chunk::load(
        lua,
        "local sig, delta = ...
        local proxy = {}
        function proxy:Connect(fn)
            local conn = sig:Connect(fn)
            delta(1)
            local alive = true
            return {
                Disconnect = function()
                    if alive then
                        alive = false
                        delta(-1)
                        conn:Disconnect()
                    end
                end,
            }
        end
        function proxy:Once(fn)
            local alive = true
            local conn = sig:Once(function(...)
                if alive then
                    alive = false
                    delta(-1)
                end
                fn(...)
            end)
            delta(1)
            return {
                Disconnect = function()
                    if alive then
                        alive = false
                        delta(-1)
                        conn:Disconnect()
                    end
                end,
            }
        end
        function proxy:Wait()
            delta(1)
            local a, b = sig:Wait()
            delta(-1)
            return a, b
        end
        return proxy",
    )
    .set_name("=Embeds.Message")
    .call((raw_msg_sig, on_msg_delta))
}

/// Drains all inbound `Embeds.Message` payloads queued for delivery to plugin VMs.
pub fn take_messages(app: &mut App) -> Vec<(std::rc::Rc<str>, Option<u64>, String, Data)> {
    std::mem::take(&mut app.kernel.slots.get_mut(&super::machine::EMBEDS).inbound_messages)
}

/// Async handler for `Embeds:CaptureAsync(id) -> ImageId?`.
pub fn capture_async(lua: &Lua, a: MultiValue, done: Completer) -> mlua::Result<()> {
    let (embed_id,): (String,) = mlua::FromLuaMulti::from_lua_multi(a, lua)?;
    #[cfg(target_arch = "wasm32")]
    {
        let _ = embed_id;
        done.complete(Data::Nil);
        Ok(())
    }
    #[cfg(not(target_arch = "wasm32"))]
    {
        let (plugin_id, vm_id) = caller_identity(lua)?;
        with_app("Embeds:CaptureAsync", |app| {
            defer_to_owner(app, move |s: &mut App, _: &mut Tx| {
                let tab_id = {
                    let embeds = s.kernel.slots.get(&EMBEDS);
                    match embeds.get_owned(&plugin_id, &embed_id).and_then(|e| e.phase.tab_id()) {
                        Some(tid) => tid,
                        None => return done.complete(Data::Nil),
                    }
                };
                if !s.workspace_panes.browser.host.has_live_sidecar() {
                    return done.complete(Data::Nil);
                }
                s.workspace_panes.browser.host.freeze_tab(tab_id, false);
                let params = serde_json::json!({ "format": "png" });
                match s
                    .workspace_panes
                    .browser
                    .host
                    .send_cdp(tab_id, "Page.captureScreenshot".to_owned(), params, None)
                {
                    Ok(req_id) => {
                        s.kernel.slots.get_mut(&EMBEDS).pending_cdp.insert(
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
                        s.sync_visible_browser_tabs();
                        done.complete(Data::Nil);
                    }
                }
            });
            Ok(())
        })
    }
}

/// Finishes an in-flight `Embeds:CaptureAsync` CDP screenshot reply, validating liveness and
/// decoded pixel bounds before storing in the plugin's `Images` store.
#[cfg(not(target_arch = "wasm32"))]
pub fn finish_capture(
    app: &mut App,
    plugin_id: &Rc<str>,
    vm_id: Option<u64>,
    reply: Result<serde_json::Value, serde_json::Value>,
    done: Completer,
) {
    // Re-evaluate tab freeze policy so an offscreen embed unfrozen for capture refreezes promptly.
    app.sync_visible_browser_tabs();
    let still_live = app.plugins.list.iter().any(|pl| {
        pl.half.id == *plugin_id && pl.running() && pl.script().and_then(|sc| sc.vm_id()) == vm_id
    });
    if !still_live {
        done.complete(Data::Nil);
        return;
    }
    let Ok(val) = reply else {
        done.complete(Data::Nil);
        return;
    };
    let Some(b64) = val.get("data").and_then(serde_json::Value::as_str) else {
        done.complete(Data::Nil);
        return;
    };
    if b64.is_empty() || b64.len() > MAX_CAPTURE_BASE64_BYTES {
        done.complete(Data::Nil);
        return;
    }
    let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(b64.as_bytes()) else {
        done.complete(Data::Nil);
        return;
    };
    if bytes.is_empty() || bytes.len() > MAX_CAPTURE_DECODED_BYTES || !has_valid_png_dimensions(&bytes) {
        done.complete(Data::Nil);
        return;
    }
    let img_id = app.plugins.shared.images.borrow_mut().add_with_vm(plugin_id, vm_id, &bytes, 0, 0);
    if img_id != 0 {
        done.complete(Data::Integer(i64::from(img_id)));
    } else {
        done.complete(Data::Nil);
    }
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
