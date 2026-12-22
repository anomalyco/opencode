//! Web camera probing and QR-code scanner bridge for [`super`] (`packages/app/src/servers/connect/`
//! `controller.ts:212-233`, `machine.ts:11-24`, `scanner.tsx`).
//!
//! Native desktop builds never show the camera scanner (`CameraSupport::None`). On `wasm32`,
//! camera availability checks `window.isSecureContext`, `navigator.mediaDevices`, camera
//! permission/devices, AND QR decoder availability before offering Scan or requesting a stream.
//! Live scanning uses native `BarcodeDetector({ formats: ['qr_code'] })` when supported and falls
//! back to a bundled pure-Rust `rqrr` software decoder (supporting normal and inverted QR codes)
//! over a `<canvas>` 2D frame grab, hosted inside Rune's `NativeView` slot so the `<video>`
//! preview stays anchored and clipped to the scanner frame across scroll, zoom, and resize.

/// `CAMERA_PROBE_TIMEOUT_MS` (`packages/app/src/servers/connect/machine.ts:11`).
pub(super) const CAMERA_PROBE_TIMEOUT_MS: u64 = 3_000;

/// What the page can tell about the camera before probing (`ServerCameraSupport`).
#[cfg_attr(not(target_arch = "wasm32"), allow(dead_code))]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CameraSupport {
    /// Native desktop: never renders camera UI or hints.
    None,
    /// Plain-HTTP web page (`!window.isSecureContext`): cannot open the camera.
    Insecure,
    /// Secure web page without `mediaDevices.getUserMedia` / `enumerateDevices`.
    Unavailable,
    /// Secure web page with media APIs: probe permissions, videoinput devices, and QR decoder.
    Probe,
}

/// Explicit camera availability state (`ServerCameraState`, `machine.ts:16-24`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CameraState {
    Hidden,
    Insecure,
    Probing { attempt: u64 },
    Available,
    Unavailable,
}

/// Explicit scanner view state (`scanner-machine.ts`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanError {
    Camera,
    Invalid,
    Decode { stale: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanState {
    Starting,
    Active { error: Option<ScanError> },
}

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::{JsCast, JsValue, closure::Closure, prelude::wasm_bindgen};

    use super::CameraSupport;

    #[wasm_bindgen(inline_js = "
let activeScan = null;

async function supportsNativeQrDetector() {
  if (typeof window === 'undefined' || typeof window.BarcodeDetector !== 'function') return false;
  try {
    if (typeof window.BarcodeDetector.getSupportedFormats === 'function') {
      const formats = await window.BarcodeDetector.getSupportedFormats();
      return Array.isArray(formats) && formats.includes('qr_code');
    }
    new window.BarcodeDetector({ formats: ['qr_code'] });
    return true;
  } catch {
    return false;
  }
}

function supportsCanvasFallback() {
  try {
    const canvas = document.createElement('canvas');
    canvas.width = 1;
    canvas.height = 1;
    return !!canvas.getContext('2d', { willReadFrequently: true });
  } catch {
    return false;
  }
}

async function resolveQrDecoderKind() {
  if (await supportsNativeQrDetector()) return 'native';
  if (supportsCanvasFallback()) return 'software';
  return 'none';
}

export function cameraSupportCode() {
  if (typeof window === 'undefined') return 0;
  if (!window.isSecureContext) return 1;
  if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function' || typeof navigator.mediaDevices.enumerateDevices !== 'function') {
    return 2;
  }
  return 3;
}

export function probeCamera(onDone) {
  let settled = false;
  const finish = (ok) => {
    if (settled) return;
    settled = true;
    try { onDone(!!ok); } catch {}
  };
  (async () => {
    try {
      const decoderKind = await resolveQrDecoderKind();
      if (decoderKind === 'none') { finish(false); return; }
      let denied = false;
      if (navigator.permissions && typeof navigator.permissions.query === 'function') {
        try {
          const perm = await navigator.permissions.query({ name: 'camera' });
          denied = perm && perm.state === 'denied';
        } catch {}
      }
      if (denied) { finish(false); return; }
      const devices = await navigator.mediaDevices.enumerateDevices();
      finish(Array.isArray(devices) && devices.some((d) => d && d.kind === 'videoinput'));
    } catch {
      finish(false);
    }
  })();
}

export function stopCameraScanner() {
  if (!activeScan) return;
  const current = activeScan;
  activeScan = null;
  current.stopped = true;
  if (current.rvfcId !== null && typeof current.video?.cancelVideoFrameCallback === 'function') {
    try { current.video.cancelVideoFrameCallback(current.rvfcId); } catch {}
  }
  current.rvfcId = null;
  if (current.timer !== null) {
    clearTimeout(current.timer);
    current.timer = null;
  }
  try {
    if (current.stream) {
      for (const track of current.stream.getTracks()) track.stop();
    }
  } catch {}
  try { current.video?.remove(); } catch {}
}

export function startCameraScanner(hostEl, onNeedSoftware, decodeSoftware, onReady, onDetected, onCameraError, onDecodeError) {
  stopCameraScanner();
  const session = { stopped: false, stream: null, timer: null, rvfcId: null, video: null };
  activeScan = session;

  const failCamera = () => {
    if (session.stopped) return;
    stopCameraScanner();
    onCameraError();
  };
  const failDecode = (stale = false) => {
    if (session.stopped) return;
    stopCameraScanner();
    onDecodeError(!!stale);
  };

  (async () => {
    const decoderKind = await resolveQrDecoderKind();
    if (session.stopped) return;
    if (decoderKind === 'none') {
      failDecode();
      return;
    }
    if (!hostEl || !navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
      failCamera();
      return;
    }

    let detector = null;
    let canvas = null;
    let ctx = null;
    if (decoderKind === 'native') {
      try {
        detector = new window.BarcodeDetector({ formats: ['qr_code'] });
      } catch {
        detector = null;
      }
    }
    if (!detector) {
      try {
        canvas = document.createElement('canvas');
        ctx = canvas.getContext('2d', { willReadFrequently: true });
      } catch {
        ctx = null;
      }
      if (!ctx) {
        failDecode();
        return;
      }
      try { onNeedSoftware(); } catch {}
    }

    let stream = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: { ideal: 'environment' } },
        audio: false,
      });
    } catch {
      failCamera();
      return;
    }
    if (session.stopped) {
      for (const track of stream.getTracks()) track.stop();
      return;
    }
    session.stream = stream;

    const video = document.createElement('video');
    video.setAttribute('playsinline', '');
    video.muted = true;
    video.autoplay = true;
    video.style.cssText = 'width:100%;height:100%;object-fit:cover;display:block;border-radius:10px;background:#000;';
    video.srcObject = stream;
    hostEl.replaceChildren(video);
    session.video = video;

    try {
      await video.play();
    } catch {
      failCamera();
      return;
    }
    if (session.stopped) {
      stopCameraScanner();
      return;
    }
    onReady();
    if (session.stopped) return;

    const SCAN_INTERVAL_MS = 100;
    let lastInvalid = '';
    let lastInvalidAt = 0;
    let lastScan = -Infinity;
    let lastPresented = null;
    let lastTime = null;
    const reportRaw = (raw) => {
      if (session.stopped || typeof raw !== 'string') return;
      const trimmed = raw.trim();
      if (!trimmed) return;
      const now = performance.now();
      if (trimmed === lastInvalid && now - lastInvalidAt < 1500) return;
      lastInvalid = trimmed;
      lastInvalidAt = now;
      onDetected(trimmed);
    };

    const scanFrame = async () => {
      if (detector) {
        const codes = await detector.detect(video);
        if (session.stopped) return true;
        reportRaw(codes?.[0]?.rawValue);
        return true;
      }
      if (ctx && canvas) {
        const vw = video.videoWidth | 0;
        const vh = video.videoHeight | 0;
        if (vw > 0 && vh > 0) {
          const scale = Math.min(1, 480 / Math.max(vw, vh));
          const w = Math.max(1, Math.round(vw * scale));
          const h = Math.max(1, Math.round(vh * scale));
          if (canvas.width !== w || canvas.height !== h) {
            canvas.width = w;
            canvas.height = h;
          }
          ctx.drawImage(video, 0, 0, w, h);
          const img = ctx.getImageData(0, 0, w, h);
          const raw = decodeSoftware(w, h, new Uint8Array(img.data.buffer, img.data.byteOffset, img.data.byteLength));
          if (session.stopped) return true;
          if (typeof raw === 'boolean') {
            failDecode(raw);
            return true;
          }
          reportRaw(raw);
          return true;
        }
      }
      return false;
    };

    if (typeof video.requestVideoFrameCallback === 'function') {
      const onFrame = async (now, meta) => {
        session.rvfcId = null;
        if (session.stopped) return;
        const ts = typeof now === 'number' && Number.isFinite(now) ? now : performance.now();
        const ready = !video.paused && !video.ended && video.readyState >= 2;
        const presented = meta && typeof meta.presentedFrames === 'number' && Number.isFinite(meta.presentedFrames)
          ? meta.presentedFrames
          : null;
        const mediaTime = presented !== null
          ? null
          : meta && Number.isFinite(meta.mediaTime)
            ? meta.mediaTime
            : Number.isFinite(video.currentTime)
              ? video.currentTime
              : null;
        const isDuplicate = presented !== null
          ? presented === lastPresented
          : mediaTime !== null && mediaTime === lastTime;
        if (ready && ts - lastScan >= SCAN_INTERVAL_MS && !isDuplicate) {
          try {
            if (await scanFrame()) {
              lastScan = ts;
              if (presented !== null) {
                lastPresented = presented;
              } else if (mediaTime !== null) {
                lastTime = mediaTime;
              }
            }
          } catch {
            failDecode(false);
          }
        }
        if (!session.stopped) {
          session.rvfcId = video.requestVideoFrameCallback(onFrame);
        }
      };
      session.rvfcId = video.requestVideoFrameCallback(onFrame);
    } else {
      const onTick = async () => {
        session.timer = null;
        if (session.stopped) return;
        const frameTime = Number.isFinite(video.currentTime) ? video.currentTime : null;
        const ready = !video.paused && !video.ended && video.readyState >= 2;
        const isDuplicate = frameTime !== null && frameTime === lastTime;
        if (ready && !isDuplicate) {
          try {
            if (await scanFrame()) {
              if (frameTime !== null) {
                lastTime = frameTime;
              }
            }
          } catch {
            failDecode(false);
          }
        }
        if (!session.stopped) {
          session.timer = setTimeout(onTick, SCAN_INTERVAL_MS);
        }
      };
      session.timer = setTimeout(onTick, SCAN_INTERVAL_MS);
    }
  })();
}
")]
    extern "C" {
        #[wasm_bindgen(js_name = cameraSupportCode)]
        fn camera_support_code() -> u32;
        #[wasm_bindgen(js_name = probeCamera)]
        fn probe_camera_js(on_done: &js_sys::Function);
        #[wasm_bindgen(js_name = startCameraScanner)]
        fn start_camera_scanner_js(
            host_el: &JsValue,
            on_need_software: &js_sys::Function,
            decode_software: &js_sys::Function,
            on_ready: &js_sys::Function,
            on_detected: &js_sys::Function,
            on_camera_error: &js_sys::Function,
            on_decode_error: &js_sys::Function,
        );
        #[wasm_bindgen(js_name = stopCameraScanner)]
        fn stop_camera_scanner_js();
    }

    /// Bundled pure-Rust QR decoder (`rqrr`) used on browsers without a native QR `BarcodeDetector`.
    /// Tries standard dark-on-light first, then inverted light-on-dark for terminal QR codes.
    pub(crate) fn decode_qr_rgba_impl(width: u32, height: u32, rgba: &[u8]) -> Option<String> {
        let (w, h) = (usize::try_from(width).ok()?, usize::try_from(height).ok()?);
        let needed = w.checked_mul(h)?.checked_mul(4)?;
        if w == 0 || h == 0 || rgba.len() < needed {
            return None;
        }
        let try_decode = |invert: bool| -> Option<String> {
            let mut grid = rqrr::PreparedImage::prepare_from_greyscale(w, h, |x, y| {
                let i = (y * w + x) * 4;
                let luma = ((u16::from(rgba[i]) * 77
                    + u16::from(rgba[i + 1]) * 150
                    + u16::from(rgba[i + 2]) * 29)
                    >> 8) as u8;
                if invert { 255 - luma } else { luma }
            });
            for item in grid.detect_grids() {
                if let Ok((_, content)) = item.decode()
                    && !content.trim().is_empty()
                {
                    return Some(content);
                }
            }
            None
        };
        try_decode(false).or_else(|| try_decode(true))
    }

    pub fn support() -> CameraSupport {
        match camera_support_code() {
            1 => CameraSupport::Insecure,
            2 => CameraSupport::Unavailable,
            3 => CameraSupport::Probe,
            _ => CameraSupport::None,
        }
    }

    pub fn probe(on_done: impl FnOnce(bool) + 'static) {
        let cb = Closure::once_into_js(move |available: bool| {
            on_done(available);
        });
        probe_camera_js(cb.unchecked_ref());
    }

    pub fn start_scanner(
        view: &rune::NativeView,
        scan_gen: u64,
        on_need_software: impl FnMut() + 'static,
        on_ready: impl FnMut() + 'static,
        on_detected: impl FnMut(String) + 'static,
        on_camera_error: impl FnMut() + 'static,
        on_decode_error: impl FnMut(bool) + 'static,
    ) {
        let host = view
            .html_element()
            .map(JsValue::from)
            .unwrap_or(JsValue::NULL);
        let need_sw = Closure::<dyn FnMut()>::new(on_need_software);
        let decode_sw = Closure::<dyn FnMut(u32, u32, js_sys::Uint8Array) -> JsValue>::new(
            move |w: u32, h: u32, bytes: js_sys::Uint8Array| {
                match crate::connect::qr_decoder_state(scan_gen) {
                    crate::connect::QrDecoderState::Loading => JsValue::NULL,
                    crate::connect::QrDecoderState::Ready => {
                        let buf = bytes.to_vec();
                        match crate::connect::decode_qr_rgba(w, h, &buf) {
                            Some(text) => JsValue::from_str(&text),
                            None => JsValue::NULL,
                        }
                    }
                    crate::connect::QrDecoderState::Failed { stale } => JsValue::from_bool(stale),
                }
            },
        );
        let ready = Closure::<dyn FnMut()>::new(on_ready);
        let detected = Closure::<dyn FnMut(String)>::new(on_detected);
        let cam_err = Closure::<dyn FnMut()>::new(on_camera_error);
        let dec_err = Closure::<dyn FnMut(bool)>::new(on_decode_error);
        start_camera_scanner_js(
            &host,
            need_sw.as_ref().unchecked_ref(),
            decode_sw.as_ref().unchecked_ref(),
            ready.as_ref().unchecked_ref(),
            detected.as_ref().unchecked_ref(),
            cam_err.as_ref().unchecked_ref(),
            dec_err.as_ref().unchecked_ref(),
        );
        need_sw.forget();
        decode_sw.forget();
        ready.forget();
        detected.forget();
        cam_err.forget();
        dec_err.forget();
    }

    pub fn stop_scanner() {
        stop_camera_scanner_js();
    }
}

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::CameraSupport;

    pub fn support() -> CameraSupport {
        CameraSupport::None
    }

    pub fn probe(_on_done: impl FnOnce(bool) + 'static) {}

    pub fn start_scanner(
        _view: &rune::NativeView,
        _scan_gen: u64,
        _on_need_software: impl FnMut() + 'static,
        _on_ready: impl FnMut() + 'static,
        _on_detected: impl FnMut(String) + 'static,
        _on_camera_error: impl FnMut() + 'static,
        _on_decode_error: impl FnMut(bool) + 'static,
    ) {}

    pub fn stop_scanner() {}
}

#[cfg(target_arch = "wasm32")]
pub(crate) use web::decode_qr_rgba_impl;
#[cfg(target_arch = "wasm32")]
pub(super) use web::{probe, start_scanner, stop_scanner, support};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{probe, start_scanner, stop_scanner, support};