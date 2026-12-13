//! Web camera probing and QR-code scanner bridge for [`super`] (`packages/app/src/servers/connect/`
//! `controller.ts:212-233`, `machine.ts:11-24`, `scanner.tsx`).
//!
//! Native desktop builds never show the camera scanner (`CameraSupport::None`). On `wasm32`,
//! camera availability is checked strictly under `window.isSecureContext` + `navigator.mediaDevices`,
//! and live scanning uses `getUserMedia` + `BarcodeDetector({ formats: ['qr_code'] })` with
//! deterministic teardown of all media tracks on cancel, detection, close, or drop.

/// `CAMERA_PROBE_TIMEOUT_MS` (`packages/app/src/servers/connect/machine.ts:11`).
pub(super) const CAMERA_PROBE_TIMEOUT_MS: u64 = 3_000;

/// What the page can tell about the camera before probing (`ServerCameraSupport`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CameraSupport {
    /// Native desktop: never renders camera UI or hints.
    None,
    /// Plain-HTTP web page (`!window.isSecureContext`): cannot open the camera.
    Insecure,
    /// Secure web page without `mediaDevices.getUserMedia` / `enumerateDevices`.
    Unavailable,
    /// Secure web page with media APIs: probe permissions + videoinput devices.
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
    Decode,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum ScanState {
    Starting,
    Active { error: Option<ScanError> },
}

#[cfg(target_arch = "wasm32")]
mod web {
    use wasm_bindgen::{JsCast, closure::Closure, prelude::wasm_bindgen};

    use super::CameraSupport;

    #[wasm_bindgen(inline_js = "
let activeScan = null;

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
  if (current.timer !== null) clearInterval(current.timer);
  try {
    if (current.stream) {
      for (const track of current.stream.getTracks()) track.stop();
    }
  } catch {}
  try { current.container?.remove(); } catch {}
}

export function startCameraScanner(onReady, onDetected, onCameraError, onDecodeError) {
  stopCameraScanner();
  const session = { stopped: false, stream: null, timer: null, container: null };
  activeScan = session;

  (async () => {
    if (!navigator.mediaDevices || typeof navigator.mediaDevices.getUserMedia !== 'function') {
      if (!session.stopped) onCameraError();
      return;
    }
    let stream = null;
    try {
      stream = await navigator.mediaDevices.getUserMedia({
        video: { facingMode: { ideal: 'environment' } },
        audio: false,
      });
    } catch {
      if (!session.stopped) onCameraError();
      return;
    }
    if (session.stopped) {
      for (const track of stream.getTracks()) track.stop();
      return;
    }
    session.stream = stream;

    const container = document.createElement('div');
    container.id = 'oc-qr-scanner-video';
    container.style.cssText = 'position:fixed;left:50%;top:50%;transform:translate(-50%,-50%);width:260px;height:260px;border-radius:10px;overflow:hidden;z-index:15;pointer-events:none;background:#000;';
    const video = document.createElement('video');
    video.setAttribute('playsinline', '');
    video.muted = true;
    video.autoplay = true;
    video.style.cssText = 'width:100%;height:100%;object-fit:cover;display:block;';
    video.srcObject = stream;
    container.append(video);
    document.body.append(container);
    session.container = container;

    try { await video.play(); } catch {}
    if (session.stopped) { stopCameraScanner(); return; }
    onReady();

    if (typeof window.BarcodeDetector !== 'function') {
      onDecodeError();
      return;
    }
    let detector = null;
    try {
      detector = new window.BarcodeDetector({ formats: ['qr_code'] });
    } catch {
      onDecodeError();
      return;
    }

    let busy = false;
    let lastInvalid = '';
    let lastInvalidAt = 0;
    session.timer = setInterval(async () => {
      if (session.stopped || busy || video.readyState < 2) return;
      busy = true;
      try {
        const codes = await detector.detect(video);
        if (session.stopped) return;
        const raw = codes?.[0]?.rawValue;
        if (typeof raw === 'string' && raw.trim()) {
          const now = performance.now();
          if (raw === lastInvalid && now - lastInvalidAt < 1500) return;
          lastInvalid = raw;
          lastInvalidAt = now;
          onDetected(raw);
        }
      } catch {
        if (!session.stopped) onDecodeError();
      } finally {
        busy = false;
      }
    }, 100);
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
            on_ready: &js_sys::Function,
            on_detected: &js_sys::Function,
            on_camera_error: &js_sys::Function,
            on_decode_error: &js_sys::Function,
        );
        #[wasm_bindgen(js_name = stopCameraScanner)]
        fn stop_camera_scanner_js();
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
        on_ready: impl FnMut() + 'static,
        on_detected: impl FnMut(String) + 'static,
        on_camera_error: impl FnMut() + 'static,
        on_decode_error: impl FnMut() + 'static,
    ) {
        let ready = Closure::<dyn FnMut()>::new(on_ready);
        let detected = Closure::<dyn FnMut(String)>::new(on_detected);
        let cam_err = Closure::<dyn FnMut()>::new(on_camera_error);
        let dec_err = Closure::<dyn FnMut()>::new(on_decode_error);
        start_camera_scanner_js(
            ready.as_ref().unchecked_ref(),
            detected.as_ref().unchecked_ref(),
            cam_err.as_ref().unchecked_ref(),
            dec_err.as_ref().unchecked_ref(),
        );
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
        _on_ready: impl FnMut() + 'static,
        _on_detected: impl FnMut(String) + 'static,
        _on_camera_error: impl FnMut() + 'static,
        _on_decode_error: impl FnMut() + 'static,
    ) {}

    pub fn stop_scanner() {}
}

#[cfg(target_arch = "wasm32")]
pub(super) use web::{probe, start_scanner, stop_scanner, support};
#[cfg(not(target_arch = "wasm32"))]
pub(super) use native::{probe, start_scanner, stop_scanner, support};