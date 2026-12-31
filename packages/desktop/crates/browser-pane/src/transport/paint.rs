use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use rune::native_surface::PlaneRecycler;

use super::{SharedCpuSlots, Surfaces};
use crate::frame;

#[derive(serde::Deserialize)]
pub(super) struct WirePaint<'a> {
    tab_id: u64,
    frame_id: u64,
    width: u32,
    height: u32,
    bgra_b64: &'a str,
    #[serde(default)]
    downscaled: bool,
}

pub(super) struct WirePaintBytes<'a> {
    pub(super) tab_id: u64,
    pub(super) frame_id: u64,
    pub(super) width: u32,
    pub(super) height: u32,
    pub(super) bgra_b64: &'a [u8],
    pub(super) downscaled: bool,
}

impl<'a> WirePaint<'a> {
    pub(super) fn into_bytes(self) -> WirePaintBytes<'a> {
        WirePaintBytes {
            tab_id: self.tab_id,
            frame_id: self.frame_id,
            width: self.width,
            height: self.height,
            bgra_b64: self.bgra_b64.as_bytes(),
            downscaled: self.downscaled,
        }
    }
}

impl WirePaintBytes<'_> {
    pub(super) fn push(self, surfaces: &Surfaces, cpu_slots: &SharedCpuSlots) -> bool {
        let surface = surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&self.tab_id).cloned();
        if let Some(surface) = surface
            && let Some((bytes, recycler)) = decode_frame(
                self.width,
                self.height,
                self.bgra_b64,
                (!surface.is_cpu_pixels_mode()).then_some(cpu_slots),
            )
        {
            let stride = (self.width as usize).saturating_mul(4);
            let pending_luma = surface.luma().measure_bgra(
                &bytes,
                self.width as usize,
                self.height as usize,
                stride,
                true,
            );
            if frame::push_bgra(&surface, self.width, self.height, bytes, self.frame_id, self.downscaled, recycler) {
                if let Some(luma) = pending_luma && surface.luma().store(luma) {
                    surface.wake_if_set();
                }
                paint_event(PaintEvent::Frame);
                return true;
            }
        }
        false
    }
}

fn take_ascii_u64(input: &[u8]) -> Option<(u64, &[u8])> {
    let digits = input.iter().take_while(|b| b.is_ascii_digit()).count();
    (digits > 0).then_some(())?;
    Some((std::str::from_utf8(&input[..digits]).ok()?.parse::<u64>().ok()?, &input[digits..]))
}

fn take_field<'a>(s: &'a [u8], key: &[u8]) -> Option<(u64, &'a [u8])> {
    take_ascii_u64(s.strip_prefix(key)?)
}

/// Parses the canonical `serde_json` layout emitted by `opencode-browser-engine` for `CpuFrame`
/// without scanning the multi-megabyte base64 payload for escapes (`base64::decode` validates it).
pub(super) fn parse_cpu_frame_bytes(line: &[u8]) -> Option<WirePaintBytes<'_>> {
    let trimmed = line.strip_suffix(b"\n").unwrap_or(line);
    let trimmed = trimmed.strip_suffix(b"\r").unwrap_or(trimmed);
    let (tab_id, rest) = take_field(trimmed, b"{\"type\":\"cpu_frame\",\"tab_id\":")?;
    let (frame_id, rest) = take_field(rest, b",\"frame_id\":")?;
    let (width, rest) = take_field(rest, b",\"width\":")?;
    let (height, rest) = take_field(rest, b",\"height\":")?;
    let rest = rest.strip_prefix(b",\"bgra_b64\":\"")?;
    let (bgra_b64, downscaled) = if let Some(b64) = rest.strip_suffix(b"\"}") {
        (b64, false)
    } else if let Some(b64) = rest.strip_suffix(b"\",\"downscaled\":true}") {
        (b64, true)
    } else if let Some(b64) = rest.strip_suffix(b"\",\"downscaled\":false}") {
        (b64, false)
    } else {
        return None;
    };
    let (width, height) = (u32::try_from(width).ok()?, u32::try_from(height).ok()?);
    let raw_len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    (raw_len > 0 && base64::encoded_len(raw_len, true)? == bgra_b64.len())
        .then_some(WirePaintBytes { tab_id, frame_id, width, height, bgra_b64, downscaled })
}

pub(crate) enum PaintEvent { Navigate, Frame }

#[derive(Clone, Copy)]
enum PaintTrace { Start, NavigatedBeforeFirst, AwaitNavigation, AwaitPaint, Complete }

impl PaintTrace {
    fn step(&mut self, event: PaintEvent) -> &'static [&'static str] {
        use PaintTrace::*;
        let (next, marks): (_, &[_]) = match (*self, event) {
            (Start, PaintEvent::Navigate) => (NavigatedBeforeFirst, &[]),
            (Start, PaintEvent::Frame) => (AwaitNavigation, &["browser.page.first_frame"]),
            (NavigatedBeforeFirst, PaintEvent::Frame) => {
                (Complete, &["browser.page.first_frame", "browser.page.painted"])
            }
            (AwaitNavigation, PaintEvent::Navigate) => (AwaitPaint, &[]),
            (AwaitPaint, PaintEvent::Frame) => (Complete, &["browser.page.painted"]),
            _ => return &[],
        };
        *self = next;
        marks
    }
}

pub(crate) fn paint_event(event: PaintEvent) {
    static TRACE: Mutex<PaintTrace> = Mutex::new(PaintTrace::Start);
    let marks = TRACE.lock().unwrap_or_else(PoisonError::into_inner).step(event);
    for mark in marks {
        rune::marks::mark(mark);
    }
}

/// `on_paint` sends one tightly packed, top-down BGRA plane with standard padded base64.
fn decode_frame(
    width: u32,
    height: u32,
    encoded: &[u8],
    cpu_slots: Option<&SharedCpuSlots>,
) -> Option<(Vec<u8>, Option<Arc<dyn PlaneRecycler>>)> {
    let len = (width as usize).checked_mul(height as usize)?.checked_mul(4)?;
    if len == 0 || base64::encoded_len(len, true)? != encoded.len() {
        return None;
    }
    let (mut out, recycler) = match cpu_slots {
        Some(slots) => {
            let (buf, recycler) = slots.acquire_fallback_bgra(len);
            (buf, Some(recycler))
        }
        None => (vec![0u8; len], None),
    };
    if base64::engine::general_purpose::STANDARD
        .decode_slice(encoded, &mut out)
        .is_ok_and(|n| n == len)
    {
        Some((out, recycler))
    } else {
        if let Some(recycler) = recycler {
            recycler.recycle([out, Vec::new()]);
        }
        None
    }
}

#[cfg(windows)]
pub(super) fn push_shared(surfaces: &Surfaces, tab_id: u64, frame_id: u64, width: u32, height: u32, texture: String, release_fence: String) {
    let surface = surfaces.lock().unwrap_or_else(PoisonError::into_inner).get(&tab_id).cloned();
    if let Some(surface) = surface && surface.allows_gpu_frame() {
        let frame = rune::native_surface::windows::SharedTexture::named(texture, width, height)
            .release_fence(release_fence, frame_id);
        let _ = surface.push_gpu_frame(|ns| ns.push_shared(frame, frame_id));
    }
}

#[cfg(not(windows))]
pub(super) fn push_shared(_: &Surfaces, _: u64, _: u64, _: u32, _: u32, _: String, _: String) {}
