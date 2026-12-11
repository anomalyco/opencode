//! Engine half of the page menu's Copy image and Spellcheck / Languages items (official
//! `page-menu.ts:102, 119-150`, `native-page-menu.ts` `copyImageAt`, `setSpellCheckerEnabled`,
//! `setSpellCheckerLanguages`). The app draws the items once `Ready.menu_extras` says the engine
//! runs them (#516).
//!
//! CEF has no `copyImageAt`, so Copy image takes three DevTools steps: the image's bytes from the
//! frame's resources (`Page.getResourceContent`, which needs no CORS), a fresh isolated world in
//! that frame, and there a PNG re-encode from a `Blob` (`createImageBitmap` + `OffscreenCanvas`),
//! so every format Chromium decodes reaches the app as PNG for its clipboard
//! (`EngineMsg::CopiedImage`). The isolated world keeps the page's own scripts from replacing the
//! functions the re-encode uses.
//!
//! When `Page.getResourceContent` finds no resource (for example a top-level image served with a
//! CSP `sandbox` header such as GitHub attachments), step 2 still opens an isolated world and draws
//! the frame's already-decoded `<img>` element onto an `OffscreenCanvas` with no extra network
//! request. If that is tainted or missing (such as a cross-origin `<img>` in a sandboxed page or
//! OOPIF), the engine falls back to CEF's `BrowserHost::download_image` using the tab's cache and
//! partition. Any terminal failure logs a privacy-safe diagnostic and notifies the app
//! (`EngineMsg::CopyImageFailed`).

use std::sync::atomic::{AtomicI32, Ordering};

use base64::Engine as _;
use cef::rc::Rc as _;
use cef::{
    BrowserHost, CefString, DownloadImageCallback, Image, ImplBinaryValue, ImplBrowser,
    ImplBrowserHost, ImplDownloadImageCallback, ImplFrame, ImplImage, ImplListValue,
    ImplPreferenceManager, ImplValue, RequestContext, WrapDownloadImageCallback,
    wrap_download_image_callback,
};
use serde_json::{Value, json};

use crate::output::Output;
use crate::wire::EngineMsg;

/// The largest image (as base64) the engine reads or sends: inside the wire's 32 MiB line bound.
pub const MAX_COPIED_IMAGE_B64: usize = 24 * 1024 * 1024;
const MAX_COPIED_IMAGE_RAW: usize = (MAX_COPIED_IMAGE_B64 / 4) * 3;
const MAX_COPIED_IMAGE_DIM: usize = 8192;
const MAX_COPIED_IMAGE_PIXELS: usize = 16_777_216;
const PNG_MAGIC: [u8; 8] = [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];

/// The largest plain-text selection copied or pasted over IPC (4 MiB, well inside the 16 MiB CDP
/// and 32 MiB wire caps).
pub const MAX_COPIED_TEXT_BYTES: usize = 4 * 1024 * 1024;

const SPELLCHECK_PREF: &str = "browser.enable_spellchecking";
const DICTIONARIES_PREF: &str = "spellcheck.dictionaries";
const ACCEPT_LANGUAGES_PREF: &str = "intl.accept_languages";

fn string_list(ctx: &RequestContext, name: &str) -> Vec<String> {
    let Some(v) = ctx.preference(Some(&CefString::from(name))) else { return Vec::new() };
    if let Some(list) = v.list() {
        return (0..list.size())
            .map(|i| CefString::from(&list.string(i)).to_string())
            .filter(|s| !s.is_empty())
            .collect();
    }
    CefString::from(&v.string())
        .to_string()
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `(spellcheck on, enabled languages, offerable languages)` for an editable field's menu. The
/// offer is the enabled dictionaries plus the profile's accept-languages; empty on macOS, where
/// the system's checker picks languages itself (official offers none there either).
pub fn spellcheck_state(ctx: &RequestContext) -> (bool, Vec<String>, Vec<String>) {
    let on = ctx
        .preference(Some(&CefString::from(SPELLCHECK_PREF)))
        .is_none_or(|v| v.bool() != 0);
    let languages = string_list(ctx, DICTIONARIES_PREF);
    if cfg!(target_os = "macos") {
        return (on, languages, Vec::new());
    }
    let mut offer = languages.clone();
    for lang in string_list(ctx, ACCEPT_LANGUAGES_PREF) {
        if !offer.contains(&lang) {
            offer.push(lang);
        }
    }
    offer.truncate(32);
    (on, languages, offer)
}

fn set_pref(ctx: &RequestContext, name: &str, mut val: cef::Value) -> bool {
    let key = CefString::from(name);
    if ctx.can_set_preference(Some(&key)) == 0 {
        return false;
    }
    // `CefString::default()` maps to NULL in `cef-rs`, which `SetPreference` rejects.
    let mut err = CefString::from(" ");
    ctx.set_preference(Some(&key), Some(&mut val), Some(&mut err)) != 0
}

pub fn toggle_spellcheck(ctx: &RequestContext) {
    let (on, _, _) = spellcheck_state(ctx);
    if let Some(val) = cef::value_create() {
        val.set_bool(i32::from(!on));
        set_pref(ctx, SPELLCHECK_PREF, val);
    }
}

/// Adds or removes one language; refuses a tag the menu did not offer, and removing the last one
/// (official `page-menu.ts:143`).
pub fn toggle_language(ctx: &RequestContext, value: &str) {
    let (_, languages, offer) = spellcheck_state(ctx);
    if !offer.iter().any(|o| o == value) {
        return;
    }
    let next: Vec<String> = if languages.iter().any(|l| l == value) {
        languages.into_iter().filter(|l| l != value).collect()
    } else {
        languages.into_iter().chain([value.to_owned()]).collect()
    };
    if next.is_empty() {
        return;
    }
    let (Some(mut list), Some(val)) = (cef::list_value_create(), cef::value_create()) else { return };
    for (i, lang) in next.iter().enumerate() {
        list.set_string(i, Some(&CefString::from(lang.as_str())));
    }
    val.set_list(Some(&mut list));
    set_pref(ctx, DICTIONARIES_PREF, val);
}

/// Source handed to step 2/3 of Copy image inside the isolated world.
pub enum CopyImageSource {
    /// Raw bytes returned by `Page.getResourceContent` (base64).
    Bytes { b64: String, url: String },
    /// Fallback when `Page.getResourceContent` finds no resource (e.g. CSP `sandbox`):
    /// draw the frame's own already-decoded `<img>` element onto an `OffscreenCanvas`.
    Dom { url: String },
}

impl CopyImageSource {
    pub fn url(&self) -> &str {
        match self {
            Self::Bytes { url, .. } | Self::Dom { url } => url,
        }
    }
}

/// Outcome of inspecting a `Page.getResourceContent` reply.
pub enum ResourceContent {
    Bytes(String),
    TooLarge,
    Missing,
}

/// Outcome of step 3's PNG re-encode inside the isolated world.
pub enum EncodeOutcome {
    Png(String),
    TooLarge,
    Retryable(&'static str),
}

/// Step 1 of Copy image: the image's bytes from the frame's resources.
pub fn resource_request(id: i32, frame_id: &str, url: &str) -> String {
    json!({ "id": id, "method": "Page.getResourceContent", "params": { "frameId": frame_id, "url": url } }).to_string()
}

/// Classifies step 1's reply: usable base64 bytes, over wire cap, or missing/empty.
pub fn resource_content(result: &Value) -> ResourceContent {
    let Some(content) = result.get("content").and_then(Value::as_str) else {
        return ResourceContent::Missing;
    };
    if content.is_empty() {
        return ResourceContent::Missing;
    }
    if content.len() > MAX_COPIED_IMAGE_B64 {
        return ResourceContent::TooLarge;
    }
    let b64 = if result.get("base64Encoded").and_then(Value::as_bool) == Some(true) {
        content.to_owned()
    } else {
        base64::engine::general_purpose::STANDARD.encode(content.as_bytes())
    };
    if b64.len() > MAX_COPIED_IMAGE_B64 {
        ResourceContent::TooLarge
    } else {
        ResourceContent::Bytes(b64)
    }
}

/// Step 2: a fresh isolated world in the image's frame, so page script cannot touch step 3.
pub fn world_request(id: i32, frame_id: &str) -> String {
    json!({ "id": id, "method": "Page.createIsolatedWorld", "params": { "frameId": frame_id, "worldName": "opencode-copy-image" } })
        .to_string()
}

/// Step 3 (primary): re-encode raw resource bytes as PNG in the isolated world.
pub fn encode_request(id: i32, world: &Value, b64: &str) -> Option<String> {
    let context_id = world.get("executionContextId").and_then(Value::as_i64)?;
    let b64_json = serde_json::to_string(b64).ok()?;
    let expression = format!(
        r#"(async () => {{
  const raw = atob({b64_json}); const bytes = new Uint8Array(raw.length);
  for (let i = 0; i < raw.length; i++) bytes[i] = raw.charCodeAt(i);
  let image;
  try {{ image = await createImageBitmap(new Blob([bytes])); }} catch {{
    // `createImageBitmap` takes no SVG from a Blob; an image element does.
    image = new Image(); const src = URL.createObjectURL(new Blob([bytes], {{ type: "image/svg+xml" }}));
    try {{ image.src = src; await image.decode(); }} catch {{ return {{ error: "encode_failed" }}; }} finally {{ URL.revokeObjectURL(src); }}
  }}
  const width = image.naturalWidth || image.width, height = image.naturalHeight || image.height;
  // A tiny file can claim a huge size (an SVG's own width and height): refuse it before the canvas.
  if (!(width > 0 && height > 0)) return {{ error: "encode_failed" }};
  if (width > 8192 || height > 8192 || width * height > 16777216) return {{ error: "too_large" }};
  const canvas = new OffscreenCanvas(width, height);
  const ctx = canvas.getContext("2d");
  if (!ctx) return {{ error: "encode_failed" }};
  try {{
    ctx.drawImage(image, 0, 0, width, height);
    const png = new Uint8Array(await (await canvas.convertToBlob({{ type: "image/png" }})).arrayBuffer());
    let s = ""; for (let i = 0; i < png.length; i += 32768) s += String.fromCharCode.apply(null, png.subarray(i, i + 32768));
    return {{ png: btoa(s) }};
  }} catch {{
    return {{ error: "encode_failed" }};
  }}
}})()"#
    );
    let msg = json!({
        "id": id,
        "method": "Runtime.evaluate",
        "params": { "expression": expression, "contextId": context_id, "awaitPromise": true, "returnByValue": true },
    });
    Some(msg.to_string())
}

/// Step 3 (fallback): draw the frame's own already-decoded `<img>` element onto an
/// `OffscreenCanvas` in the isolated world. Handles top-level CSP `sandbox` image documents
/// (such as GitHub attachments) where `Page.getResourceContent` reports no resource, without
/// issuing a second network request.
pub fn encode_dom_image_request(id: i32, world: &Value, url: &str) -> Option<String> {
    let context_id = world.get("executionContextId").and_then(Value::as_i64)?;
    let url_json = serde_json::to_string(url).ok()?;
    let expression = format!(
        r#"(async () => {{
  const target = {url_json};
  const ready = (el) => el && el.complete && (el.naturalWidth || 0) > 0 && (el.naturalHeight || 0) > 0;
  let image = null;
  for (const el of document.images) {{
    if (ready(el) && (el.currentSrc === target || el.src === target)) {{ image = el; break; }}
  }}
  if (!image && document.images.length === 1 && String(document.contentType || "").toLowerCase().startsWith("image/")) {{
    if (ready(document.images[0])) image = document.images[0];
  }}
  if (!image) {{
    const stack = [document];
    let visited = 0;
    while (stack.length > 0 && visited < 10000 && !image) {{
      const root = stack.pop();
      if (!root || !root.querySelectorAll) continue;
      for (const el of root.querySelectorAll("*")) {{
        if (++visited > 10000) break;
        if (el.tagName === "IMG" && ready(el) && (el.currentSrc === target || el.src === target)) {{
          image = el;
          break;
        }}
        if (el.shadowRoot) stack.push(el.shadowRoot);
      }}
    }}
  }}
  if (!image) return {{ error: "not_found" }};
  const width = image.naturalWidth || image.width, height = image.naturalHeight || image.height;
  if (!(width > 0 && height > 0)) return {{ error: "encode_failed" }};
  if (width > 8192 || height > 8192 || width * height > 16777216) return {{ error: "too_large" }};
  const canvas = new OffscreenCanvas(width, height);
  const ctx = canvas.getContext("2d");
  if (!ctx) return {{ error: "encode_failed" }};
  try {{
    ctx.drawImage(image, 0, 0, width, height);
    const png = new Uint8Array(await (await canvas.convertToBlob({{ type: "image/png" }})).arrayBuffer());
    let s = ""; for (let i = 0; i < png.length; i += 32768) s += String.fromCharCode.apply(null, png.subarray(i, i + 32768));
    return {{ png: btoa(s) }};
  }} catch (e) {{
    return {{ error: e && e.name === "SecurityError" ? "tainted" : "encode_failed" }};
  }}
}})()"#
    );
    let msg = json!({
        "id": id,
        "method": "Runtime.evaluate",
        "params": { "expression": expression, "contextId": context_id, "awaitPromise": true, "returnByValue": true },
    });
    Some(msg.to_string())
}

/// Classifies step 3's `Runtime.evaluate` reply.
pub fn parse_encode_outcome(result: &Value) -> EncodeOutcome {
    if result.get("exceptionDetails").is_some() {
        return EncodeOutcome::Retryable("eval_exception");
    }
    let Some(val) = result.get("result").and_then(|r| r.get("value")) else {
        return EncodeOutcome::Retryable("invalid_result");
    };
    if let Some(png) = val.get("png").and_then(Value::as_str) {
        if png.len() > MAX_COPIED_IMAGE_B64 {
            return EncodeOutcome::TooLarge;
        }
        return if png.starts_with("iVBORw0KGgo") {
            EncodeOutcome::Png(png.to_owned())
        } else {
            EncodeOutcome::Retryable("invalid_png")
        };
    }
    match val.get("error").and_then(Value::as_str) {
        Some("too_large") => EncodeOutcome::TooLarge,
        Some("not_found") => EncodeOutcome::Retryable("not_found"),
        Some("tainted") => EncodeOutcome::Retryable("tainted"),
        Some("encode_failed") => EncodeOutcome::Retryable("encode_failed"),
        _ => EncodeOutcome::Retryable("invalid_result"),
    }
}

/// Logs a privacy-safe diagnostic (origin only, never path/query/credentials) and notifies the
/// app that Copy image failed so the user gets visible feedback instead of silent nothing.
pub fn report_copy_image_failure(tab_id: u64, url: &str, stage: &str, reason: &str, out_tx: &Output) {
    let _ = out_tx.send(EngineMsg::PageDiagnostic {
        tab_id,
        level: "warn".into(),
        event: "browser copy image failed".into(),
        fields: json!({
            "stage": stage,
            "reason": reason,
            "origin": crate::diagnostics::log_origin(url),
        }),
    });
    let _ = out_tx.send(EngineMsg::CopyImageFailed {
        tab_id,
        reason: reason.to_owned(),
    });
}

fn encode_cef_image_png(image: &Image) -> Result<String, &'static str> {
    if image.is_empty() != 0 {
        return Err("empty_image");
    }
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return Err("empty_image");
    }
    if w > MAX_COPIED_IMAGE_DIM
        || h > MAX_COPIED_IMAGE_DIM
        || w.saturating_mul(h) > MAX_COPIED_IMAGE_PIXELS
    {
        return Err("too_large");
    }
    let (mut pw, mut ph) = (0, 0);
    let bin = image.as_png(1.0, 1, Some(&mut pw), Some(&mut ph)).ok_or("encode_failed")?;
    let size = bin.size();
    if size < PNG_MAGIC.len() {
        return Err("encode_failed");
    }
    if size > MAX_COPIED_IMAGE_RAW {
        return Err("too_large");
    }
    let mut bytes = vec![0u8; size];
    let read = bin.data(Some(&mut bytes), 0);
    if read < PNG_MAGIC.len() || !bytes.starts_with(&PNG_MAGIC) {
        return Err("invalid_png");
    }
    bytes.truncate(read);
    let b64 = base64::engine::general_purpose::STANDARD.encode(&bytes);
    if b64.len() > MAX_COPIED_IMAGE_B64 {
        return Err("too_large");
    }
    Ok(b64)
}

wrap_download_image_callback! {
    struct CopyImageDownloadCallback {
        tab_id: u64,
        url: String,
        out_tx: Output,
    }

    impl DownloadImageCallback {
        fn on_download_image_finished(
            &self,
            _image_url: Option<&CefString>,
            http_status_code: ::std::os::raw::c_int,
            image: Option<&mut Image>,
        ) {
            let status_ok = http_status_code == 0 || (200..300).contains(&http_status_code);
            if !status_ok {
                report_copy_image_failure(self.tab_id, &self.url, "download_image", "http_error", &self.out_tx);
                return;
            }
            let Some(img) = image else {
                report_copy_image_failure(self.tab_id, &self.url, "download_image", "empty_image", &self.out_tx);
                return;
            };
            match encode_cef_image_png(img) {
                Ok(png_b64) => {
                    let _ = self.out_tx.send(EngineMsg::CopiedImage { tab_id: self.tab_id, png_b64 });
                }
                Err(reason) => {
                    report_copy_image_failure(self.tab_id, &self.url, "download_image", reason, &self.out_tx);
                }
            }
        }
    }
}

/// Secondary Copy image fallback: fetches/decodes the image through CEF's `BrowserHost::download_image`
/// using the tab's cache and partition (`bypass_cache = 0`). Returns `false` when the URL is not
/// eligible (non-HTTP(S)).
pub fn start_download_image_fallback(tab_id: u64, host: &BrowserHost, url: &str, out_tx: &Output) -> bool {
    if browser_policy::destination_origin(url).is_none() {
        return false;
    }
    let mut cb = CopyImageDownloadCallback::new(tab_id, url.to_owned(), out_tx.clone());
    host.download_image(
        Some(&CefString::from(url)),
        0, // is_favicon = false
        0, // max_image_size = 0 (preserve full dimensions; bounded before PNG encoding)
        0, // bypass_cache = false
        Some(&mut cb),
    );
    true
}

/// Truncates `s` to at most `max_bytes` on a UTF-8 character boundary.
pub fn truncate_utf8(s: &str, max_bytes: usize) -> String {
    if s.len() <= max_bytes {
        return s.to_owned();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_owned()
}

/// Starts the Copy image pipeline for a held context menu.
pub(crate) fn start_copy_image(
    tab_id: u64,
    t: &crate::engine::ManagedTab,
    next_cdp_id: &AtomicI32,
    url: &str,
    frame_id: Option<String>,
    out_tx: &Output,
) {
    // The menu's own frame when the engine knows it on the tab's session (or CEF's reported
    // frame/main frame on unarmed human tabs), else the main frame (an image in an out-of-process
    // frame falls back via `download_image`).
    let frame = {
        let ledger = t.cdp_ledger.lock().unwrap();
        frame_id
            .as_ref()
            .filter(|f| ledger.is_root_session_frame(f))
            .cloned()
            .or_else(|| ledger.main_frame_id())
            .or(frame_id)
            .or_else(|| {
                t.browser
                    .main_frame()
                    .map(|f| CefString::from(&f.identifier()).to_string())
                    .filter(|s| !s.is_empty())
            })
    };
    if let Some(frame) = frame {
        let msg_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
        t.cdp_id_map.lock().unwrap().insert(
            msg_id,
            crate::handlers::CdpPending::CopyImageContent {
                frame_id: frame.clone(),
                url: url.to_owned(),
            },
        );
        let raw = resource_request(msg_id, &frame, url);
        if t.host.send_dev_tools_message(Some(raw.as_bytes())) != 1 {
            t.cdp_id_map.lock().unwrap().remove(&msg_id);
            if t.preview.is_some() || !start_download_image_fallback(tab_id, &t.host, url, out_tx) {
                report_copy_image_failure(tab_id, url, "resource_send", "devtools_rejected", out_tx);
            }
        }
    } else if t.preview.is_some() || !start_download_image_fallback(tab_id, &t.host, url, out_tx) {
        report_copy_image_failure(tab_id, url, "start", "no_frame", out_tx);
    }
}

/// Step 1 of host-bridged Copy/Cut: create an isolated world in the focused frame.
pub fn copy_selection_world_request(id: i32, frame_id: &str, session_id: Option<&str>) -> String {
    let mut msg = json!({
        "id": id,
        "method": "Page.createIsolatedWorld",
        "params": { "frameId": frame_id, "worldName": "opencode-clipboard" },
    });
    if let Some(sid) = session_id {
        msg["sessionId"] = Value::String(sid.to_owned());
    }
    msg.to_string()
}

/// Step 2 of host-bridged Copy/Cut: read the selected text (and whether it is editable/cuttable)
/// inside the isolated world without triggering CEF's OS clipboard or page `copy` listeners.
pub fn copy_selection_eval_request(id: i32, world: &Value, session_id: Option<&str>) -> Option<String> {
    let context_id = world.get("executionContextId").and_then(Value::as_i64)?;
    let expression = r#"(() => {
  let doc = document;
  let win = window;
  let root = doc;
  let active = doc.activeElement;
  for (let depth = 0; depth < 16 && active; depth++) {
    if (active.shadowRoot && active.shadowRoot.activeElement) {
      root = active.shadowRoot;
      active = active.shadowRoot.activeElement;
      continue;
    }
    if (active.tagName === "IFRAME") {
      try {
        if (active.contentDocument && active.contentWindow) {
          doc = active.contentDocument;
          win = active.contentWindow;
          root = doc;
          active = doc.activeElement;
          continue;
        }
      } catch {}
    }
    break;
  }
  const cap = (s) => (s.length > 4194304 ? s.slice(0, 4194304) : s);
  if (active && (active.tagName === "TEXTAREA" || active.tagName === "INPUT")) {
    const type = String(active.type || "").toLowerCase();
    if (type === "password") return { text: "", canCut: false };
    const start = typeof active.selectionStart === "number" ? active.selectionStart : 0;
    const end = typeof active.selectionEnd === "number" ? active.selectionEnd : 0;
    if (end > start) {
      return { text: cap(String(active.value || "").slice(start, end)), canCut: !active.readOnly && !active.disabled };
    }
  }
  let sel = (root && typeof root.getSelection === "function") ? root.getSelection() : null;
  if (!sel || !sel.toString()) sel = win.getSelection();
  const text = sel ? sel.toString() : "";
  if (!text) return { text: "", canCut: false };
  let canCut = doc.designMode === "on" || Boolean(active && active.isContentEditable);
  if (!canCut && sel && sel.rangeCount > 0) {
    for (const raw of [sel.anchorNode, sel.focusNode]) {
      let node = raw;
      if (node && node.nodeType === 3) node = node.parentElement;
      if (node && node.isContentEditable) { canCut = true; break; }
    }
  }
  return { text: cap(text), canCut };
})()"#;
    let mut msg = json!({
        "id": id,
        "method": "Runtime.evaluate",
        "params": { "expression": expression, "contextId": context_id, "returnByValue": true },
    });
    if let Some(sid) = session_id {
        msg["sessionId"] = Value::String(sid.to_owned());
    }
    Some(msg.to_string())
}

/// Parses `{ text, canCut }` returned by `copy_selection_eval_request`.
pub fn copy_selection_result(result: &Value) -> Option<(String, bool)> {
    let val = result.get("result")?.get("value")?;
    let text = val.get("text")?.as_str()?;
    let can_cut = val.get("canCut").and_then(Value::as_bool).unwrap_or(false);
    Some((truncate_utf8(text, MAX_COPIED_TEXT_BYTES), can_cut))
}

/// Starts host-bridged selection copy/cut on the focused frame (including attached OOPIFs).
pub(crate) fn start_copy_selection(t: &crate::engine::ManagedTab, next_cdp_id: &AtomicI32, cut: bool) {
    let focused_id = t
        .browser
        .focused_frame()
        .or_else(|| t.browser.main_frame())
        .map(|f| CefString::from(&f.identifier()).to_string())
        .filter(|s| !s.is_empty());
    let (frame_id, session_id) = {
        let ledger = t.cdp_ledger.lock().unwrap();
        if let Some(fid) = focused_id {
            if let Some(sid) = ledger.session_for_frame(&fid) {
                (Some(fid), Some(sid))
            } else if ledger.is_root_session_frame(&fid) {
                (Some(fid), None)
            } else if let Some(main) = ledger.main_frame_id() {
                (Some(main), None)
            } else {
                (Some(fid), None)
            }
        } else {
            (ledger.main_frame_id(), None)
        }
    };
    if let Some(frame_id) = frame_id {
        let msg_id = next_cdp_id.fetch_add(1, Ordering::Relaxed);
        t.cdp_id_map.lock().unwrap().insert(
            msg_id,
            crate::handlers::CdpPending::CopySelectionWorld { cut, session_id: session_id.clone() },
        );
        let raw = copy_selection_world_request(msg_id, &frame_id, session_id.as_deref());
        t.host.send_dev_tools_message(Some(raw.as_bytes()));
    }
}

/// Runs a standard Blink edit command (`HostMsg::EditCmd`) on the focused (or main) frame.
pub(crate) fn run_edit_cmd(t: &crate::engine::ManagedTab, cmd: &str) {
    let Some(frame) = t.browser.focused_frame().or_else(|| t.browser.main_frame()) else {
        return;
    };
    match cmd {
        "select_all" => frame.select_all(),
        "copy" => frame.copy(),
        "paste" => frame.paste(),
        "paste_plain" => frame.paste_and_match_style(),
        "cut" => frame.cut(),
        "undo" => frame.undo(),
        "redo" => frame.redo(),
        _ => {}
    }
}

/// Sentinel matching CEF's `CefRange::InvalidRange()` (`UINT32_MAX, UINT32_MAX`).
///
/// CEF's C-to-C++ wrapper for `ImeCommitText` and `ImeSetComposition` treats `replacement_range`
/// as a required `const CefRange&` (not `optional_param`), so passing `None` (`NULL`) causes
/// `libcef` to return immediately without forwarding the text to Blink.
pub(crate) const INVALID_CEF_RANGE: cef::Range = cef::Range { from: u32::MAX, to: u32::MAX };

/// Inserts plain text from the host clipboard into the focused widget without touching CEF's OS clipboard.
pub(crate) fn paste_host_text(t: &crate::engine::ManagedTab, text: &str) {
    if text.is_empty() {
        return;
    }
    let bounded = truncate_utf8(text, MAX_COPIED_TEXT_BYTES);
    let normalized = if bounded.contains('\r') {
        bounded.replace("\r\n", "\n").replace('\r', "\n")
    } else {
        bounded
    };
    t.host.ime_commit_text(Some(&CefString::from(normalized.as_str())), Some(&INVALID_CEF_RANGE), 0);
}
