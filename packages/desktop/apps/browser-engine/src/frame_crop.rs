//! Classification of CEF `OnAcceleratedPaint` textures (`content_rect` vs `coded_size` and
//! `source_size`), explicit per-tab repaint recovery state machine, and trailing screen-info
//! settle debounce.
//!
//! Chromium's `viz::FrameSinkVideoCapturerImpl` captures compositor frames into a pooled texture
//! (`coded_size`) that can temporarily lag behind a viewport resize:
//! - Shrinking the viewport places the new unscaled frame centered inside the older larger
//!   texture (`content_rect.size == source_size`, `content_rect.origin != (0, 0)`) with opaque
//!   `#000000` pillarbox/letterbox margins. Extracting `content_rect` yields crisp 1:1 pixels
//!   immediately with zero black borders.
//! - Expanding the viewport causes the capturer to downscale the larger compositor frame into
//!   the older smaller texture (`content_rect.size != source_size`) with `#000000` letterbox
//!   bars. Skipping that transient frame keeps the host's previous unscaled frame pinned until
//!   the reallocated texture lands, preventing rubber-banding and black bars.

use std::time::{Duration, Instant};

use cef::AcceleratedPaintInfo;

/// Pixel rectangle inside a CEF accelerated paint texture.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct FrameRect {
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub x: u32,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub y: u32,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub width: u32,
    #[cfg_attr(target_os = "macos", allow(dead_code))]
    pub height: u32,
}

/// Classification of a CEF `OnAcceleratedPaint` texture relative to Chromium's
/// `FrameSinkVideoCapturer` `content_rect` and `source_size`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum PaintFrame {
    /// The entire texture contains 1:1 unscaled page content (`CopyResource` fast path).
    Full,
    /// Unscaled 1:1 page content occupies a strict sub-rectangle inside a larger pooled
    /// texture (shrink pillarbox/letterbox with `#000000` margins outside `content_rect`).
    Cropped(FrameRect),
    /// The capturer scaled the source compositor frame into a mismatched capture texture
    /// (e.g. downscaled an expanded viewport with `#000000` letterbox bars). Skip presenting
    /// this transient frame so the host keeps the last 1:1 frame until the reallocated buffer
    /// arrives.
    ScaledDrop,
}

/// Delay before requesting a fallback repaint after skipping a transient scaled/padded
/// resize frame, in case Chromium does not deliver a follow-up frame on its own.
const SCALED_REPAINT_DELAY: Duration = Duration::from_millis(16);

/// Maximum consecutive fallback invalidates before failing open and presenting the next frame
/// as-is so a persistent geometry mismatch can never freeze a tab or spin.
const MAX_SKIP_ATTEMPTS: u8 = 3;

/// Delay after a pure width/height resize stops before sending a single trailing
/// `notify_screen_info_changed()` so `window.screen` / `outerWidth` stay accurate without
/// doubling `SynchronizeVisualProperties` roundtrips on every drag tick.
const SCREEN_INFO_SETTLE: Duration = Duration::from_millis(120);

/// Explicit per-tab repaint recovery state machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum RepaintNeed {
    #[default]
    Idle,
    /// Every texture slot in the ring was unread; repaint once the host frees one.
    #[cfg_attr(not(windows), allow(dead_code))]
    WaitingForSlot,
    /// A transient scaled/padded resize frame was skipped; repaint after `after` if no
    /// crisp 1:1 frame lands first, up to `MAX_SKIP_ATTEMPTS` retries.
    WaitingForUnscaled { after: Instant, attempts: u8 },
    /// Fallback invalidates exhausted without a crisp 1:1 frame: fail open and present
    /// transient frames as-is until a clean frame arrives or a new resize starts.
    AllowFallback,
}

impl RepaintNeed {
    /// Earliest instant at which the engine loop needs to wake to service this state.
    pub(crate) fn wake_at(self, now: Instant, slot_retry: Duration) -> Option<Instant> {
        match self {
            Self::Idle | Self::AllowFallback => None,
            Self::WaitingForSlot => Some(now + slot_retry),
            Self::WaitingForUnscaled { after, .. } => Some(after),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepaintEvent {
    /// A crisp 1:1 frame was copied/delivered.
    Delivered,
    /// Every slot in the ring was unread.
    #[cfg_attr(not(windows), allow(dead_code))]
    RingFull,
    /// A transient scaled or uncroppable padded resize frame was seen.
    SkippedTransient { now: Instant },
    /// Poll tick checking whether a fallback `invalidate()` should fire now.
    Poll { now: Instant, has_free_slot: bool },
    /// A new viewport resize arrived: re-arm transient filtering if previously failed open.
    Resized,
    /// Tab went to sleep, reconnected, or released its GPU ring.
    Cleared,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum RepaintEffect {
    None,
    /// Caller should invoke `host.invalidate(PaintElementType::default())`.
    Invalidate,
    /// Fail-open cap reached: caller should present the transient frame as-is.
    PresentFallback,
}

/// Pure transition function for [`RepaintNeed`].
pub(crate) fn step_repaint(state: &mut RepaintNeed, event: RepaintEvent) -> RepaintEffect {
    match (*state, event) {
        (RepaintNeed::AllowFallback, RepaintEvent::Resized) => {
            *state = RepaintNeed::Idle;
            RepaintEffect::None
        }
        (_, RepaintEvent::Delivered | RepaintEvent::Cleared) => {
            *state = RepaintNeed::Idle;
            RepaintEffect::None
        }
        (_, RepaintEvent::RingFull) => {
            *state = RepaintNeed::WaitingForSlot;
            RepaintEffect::None
        }
        (RepaintNeed::AllowFallback, RepaintEvent::SkippedTransient { .. }) => {
            RepaintEffect::PresentFallback
        }
        (RepaintNeed::WaitingForUnscaled { .. }, RepaintEvent::SkippedTransient { .. }) => {
            // Preserve the earliest deadline and attempt count so consecutive transient frames
            // during a drag cannot starve fallback recovery.
            RepaintEffect::None
        }
        (_, RepaintEvent::SkippedTransient { now }) => {
            *state = RepaintNeed::WaitingForUnscaled {
                after: now + SCALED_REPAINT_DELAY,
                attempts: 0,
            };
            RepaintEffect::None
        }
        (RepaintNeed::WaitingForSlot, RepaintEvent::Poll { has_free_slot: true, .. }) => {
            *state = RepaintNeed::Idle;
            RepaintEffect::Invalidate
        }
        (RepaintNeed::WaitingForUnscaled { after, attempts }, RepaintEvent::Poll { now, has_free_slot })
            if now >= after =>
        {
            if !has_free_slot {
                *state = RepaintNeed::WaitingForSlot;
                return RepaintEffect::None;
            }
            let next_attempts = attempts.saturating_add(1);
            if next_attempts >= MAX_SKIP_ATTEMPTS {
                *state = RepaintNeed::AllowFallback;
            } else {
                *state = RepaintNeed::WaitingForUnscaled {
                    after: now + SCALED_REPAINT_DELAY,
                    attempts: next_attempts,
                };
            }
            RepaintEffect::Invalidate
        }
        _ => RepaintEffect::None,
    }
}

/// Explicit trailing `notify_screen_info_changed()` debounce state per tab so pure width/height
/// drags avoid double `SynchronizeVisualProperties` calls without leaving `window.screen` or
/// `outerWidth`/`outerHeight` stale once the drag settles.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum ScreenInfoSync {
    #[default]
    Idle,
    Pending { at: Instant },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ScreenInfoEvent {
    /// Width/height changed at constant scale: schedule a trailing sync once drag settles.
    Resized { now: Instant },
    /// Scale changed (already synced immediately) or tab slept/reconnected.
    Cleared,
    /// Poll tick checking whether the trailing sync is due.
    Poll { now: Instant },
}

impl ScreenInfoSync {
    pub(crate) fn wake_at(self) -> Option<Instant> {
        match self {
            Self::Idle => None,
            Self::Pending { at } => Some(at),
        }
    }

    /// Returns `true` when the caller should call `host.notify_screen_info_changed()`.
    pub(crate) fn step(&mut self, event: ScreenInfoEvent) -> bool {
        match (*self, event) {
            (_, ScreenInfoEvent::Cleared) => {
                *self = Self::Idle;
                false
            }
            (_, ScreenInfoEvent::Resized { now }) => {
                *self = Self::Pending { at: now + SCREEN_INFO_SETTLE };
                false
            }
            (Self::Pending { at }, ScreenInfoEvent::Poll { now }) if now >= at => {
                *self = Self::Idle;
                true
            }
            _ => false,
        }
    }
}

/// Classifies `info`'s `content_rect` against `tex_w x tex_h` and `source_size` so resize-time
/// pillarboxes are cropped to 1:1 pixels and downscaled letterboxed frames are skipped.
///
/// Malformed or out-of-bounds metadata fails open to `PaintFrame::Full` (pre-PR behavior).
/// When `has_source_size == 0`, a letterboxed frame is classified as `Cropped`, stripping black
/// margins even when scaling cannot be distinguished.
pub(crate) fn classify(info: &AcceleratedPaintInfo, tex_w: u32, tex_h: u32) -> PaintFrame {
    let cr = &info.extra.content_rect;
    if tex_w == 0 || tex_h == 0 || cr.width <= 0 || cr.height <= 0 || cr.x < 0 || cr.y < 0 {
        return PaintFrame::Full;
    }
    let (x, y, w, h) = (cr.x as u32, cr.y as u32, cr.width as u32, cr.height as u32);
    if x.saturating_add(w) > tex_w || y.saturating_add(h) > tex_h {
        return PaintFrame::Full;
    }
    if info.extra.has_source_size != 0 {
        let src = &info.extra.source_size;
        if src.width > 0
            && src.height > 0
            && ((cr.width - src.width).abs() > 1 || (cr.height - src.height).abs() > 1)
        {
            return PaintFrame::ScaledDrop;
        }
    }
    if x == 0 && y == 0 && w == tex_w && h == tex_h {
        PaintFrame::Full
    } else {
        PaintFrame::Cropped(FrameRect { x, y, width: w, height: h })
    }
}

pub(crate) fn trace_enabled() -> bool {
    static ENABLED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ENABLED.get_or_init(|| {
        std::env::var("OPENCODE_BROWSER_FRAME_TRACE").is_ok_and(|v| !v.is_empty() && v != "0")
    })
}
