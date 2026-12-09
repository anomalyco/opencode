//! Owning wrappers for `libghostty-vt` key, mouse, and paste encoders.

use std::ffi::{c_char, c_int};

use super::{OwnedRaw, OwnedTerminal};
use crate::ffi::{self, *};
use crate::types::{KeyAction, MouseBtn, MouseKind};

/// Valid modifier bits accepted by `libghostty-vt` key/mouse events.
const VALID_MODS: GhosttyMods =
    GHOSTTY_MODS_SHIFT | GHOSTTY_MODS_CTRL | GHOSTTY_MODS_ALT | GHOSTTY_MODS_SUPER;

/// Largest finite `f32` strictly below `2^31` (`i32::MAX` rounded down to `f32` precision) so
/// mouse pixel coordinates stay non-negative, finite, and inside signed 32-bit integer range.
const MAX_MOUSE_PX: f32 = 2_147_483_520.0;

#[inline]
fn sanitize_px(v: f32) -> f32 {
    if v.is_finite() {
        v.clamp(0.0, MAX_MOUSE_PX)
    } else {
        0.0
    }
}

/// Clears the borrowed UTF-8 pointer stored in a `GhosttyKeyEvent` on scope exit or unwind so the
/// reusable event handle never retains a dangling pointer.
struct ClearUtf8<'a>(&'a OwnedRaw);

impl Drop for ClearUtf8<'_> {
    fn drop(&mut self) {
        // SAFETY: `self.0` owns a live `GhosttyKeyEvent` exclusively borrowed for the duration of
        // `KeyEncoder::encode`.
        #[allow(unsafe_code)]
        unsafe {
            ffi::ghostty_key_event_set_utf8(self.0.as_ptr(), std::ptr::null(), 0);
        }
    }
}

/// Inputs to [`KeyEncoder::encode`]. Closed Rust enums/scalars ensure no invalid discriminant or
/// out-of-range Unicode scalar can cross into `libghostty-vt` (`ReleaseFast`).
pub(crate) struct KeyEncodeParams<'a> {
    pub(crate) action: KeyAction,
    pub(crate) key: GhosttyKey,
    pub(crate) mods: GhosttyMods,
    pub(crate) consumed_mods: GhosttyMods,
    pub(crate) utf8: &'a str,
    pub(crate) unshifted_codepoint: Option<char>,
}

/// Reusable `GhosttyKeyEncoder` + `GhosttyKeyEvent` pair.
pub(crate) struct KeyEncoder {
    // Declared event-before-encoder for child-before-parent teardown order:
    event: OwnedRaw,
    encoder: OwnedRaw,
}

impl KeyEncoder {
    pub(crate) fn new() -> Result<Self, String> {
        // SAFETY: Each `(new, free)` pair matches its `libghostty-vt` C ABI constructor and
        // destructor using the default (`NULL`) allocator; `opt_alt` matches `GhosttyOptionAsAlt`.
        #[allow(unsafe_code)]
        let (encoder, event) = unsafe {
            let encoder = OwnedRaw::alloc(
                ffi::ghostty_key_encoder_new,
                ffi::ghostty_key_encoder_free,
                "key_encoder_new",
            )?;
            let event = OwnedRaw::alloc(
                ffi::ghostty_key_event_new,
                ffi::ghostty_key_event_free,
                "key_event_new",
            )?;
            let opt_alt = GHOSTTY_OPTION_AS_ALT_TRUE;
            ffi::ghostty_key_encoder_setopt(
                encoder.as_ptr(),
                GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                (&opt_alt as *const c_int).cast(),
            );
            (encoder, event)
        };
        Ok(Self { event, encoder })
    }

    pub(crate) fn encode(&mut self, term: &OwnedTerminal, params: KeyEncodeParams<'_>) -> Vec<u8> {
        let action = match params.action {
            KeyAction::Release => GHOSTTY_KEY_ACTION_RELEASE,
            KeyAction::Press => GHOSTTY_KEY_ACTION_PRESS,
            KeyAction::Repeat => GHOSTTY_KEY_ACTION_REPEAT,
        };
        let mods = params.mods & VALID_MODS;
        let consumed_mods = params.consumed_mods & VALID_MODS;
        let utf8_bytes = params.utf8.as_bytes();
        let unshifted = params.unshifted_codepoint.map_or(0, u32::from);

        let mut buf = [0u8; 128];
        let mut written = 0usize;
        let enc = self.encoder.as_ptr();
        let ev = self.event.as_ptr();
        let _clear_utf8 = ClearUtf8(&self.event);
        // SAFETY: `enc`, `ev`, and `term` are live handles (`&mut self` serializes access to the
        // encoder/event); `action`, `params.key`, `mods`, `consumed_mods`, and `unshifted` are
        // validated from closed Rust types; `opt_alt` matches `GhosttyOptionAsAlt`; `utf8_bytes`
        // lives across `ghostty_key_encoder_encode` and `_clear_utf8` resets the pointer on exit
        // or unwind; `buf` and `&mut written` are valid writable stack storage.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_key_encoder_setopt_from_terminal(enc, term.as_ptr());
            // Taking the terminal's options resets Option-as-Alt to Ghostty's default (off), and on
            // macOS that drops the Esc an Alt chord (Option as Meta) sends: Option+B wrote "b".
            let opt_alt = GHOSTTY_OPTION_AS_ALT_TRUE;
            ffi::ghostty_key_encoder_setopt(
                enc,
                GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT,
                (&opt_alt as *const c_int).cast(),
            );
            ffi::ghostty_key_event_set_action(ev, action);
            ffi::ghostty_key_event_set_key(ev, params.key);
            ffi::ghostty_key_event_set_mods(ev, mods);
            ffi::ghostty_key_event_set_consumed_mods(ev, consumed_mods);
            ffi::ghostty_key_event_set_composing(ev, false);
            if utf8_bytes.is_empty() {
                ffi::ghostty_key_event_set_utf8(ev, std::ptr::null(), 0);
            } else {
                ffi::ghostty_key_event_set_utf8(
                    ev,
                    utf8_bytes.as_ptr().cast::<c_char>(),
                    utf8_bytes.len(),
                );
            }
            ffi::ghostty_key_event_set_unshifted_codepoint(ev, unshifted);
            ffi::ghostty_key_encoder_encode(
                enc,
                ev,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
                &mut written,
            )
        };
        if rc == GHOSTTY_SUCCESS && written > 0 && written <= buf.len() {
            buf[..written].to_vec()
        } else {
            Vec::new()
        }
    }
}

/// Inputs to [`MouseEncoder::encode`]. Closed Rust enums ensure no invalid discriminant crosses
/// into `libghostty-vt` (`ReleaseFast`).
pub(crate) struct MouseEncodeParams {
    pub(crate) columns: u16,
    pub(crate) rows: u16,
    pub(crate) cell_width: u32,
    pub(crate) cell_height: u32,
    pub(crate) action: MouseKind,
    pub(crate) button: Option<MouseBtn>,
    pub(crate) mods: GhosttyMods,
    pub(crate) x_px: f32,
    pub(crate) y_px: f32,
}

/// Reusable `GhosttyMouseEncoder` + `GhosttyMouseEvent` pair.
pub(crate) struct MouseEncoder {
    // Declared event-before-encoder for child-before-parent teardown order:
    event: OwnedRaw,
    encoder: OwnedRaw,
}

impl MouseEncoder {
    pub(crate) fn new() -> Result<Self, String> {
        // SAFETY: Each `(new, free)` pair matches its `libghostty-vt` C ABI constructor and
        // destructor using the default (`NULL`) allocator.
        #[allow(unsafe_code)]
        let (encoder, event) = unsafe {
            let encoder = OwnedRaw::alloc(
                ffi::ghostty_mouse_encoder_new,
                ffi::ghostty_mouse_encoder_free,
                "mouse_encoder_new",
            )?;
            let event = OwnedRaw::alloc(
                ffi::ghostty_mouse_event_new,
                ffi::ghostty_mouse_event_free,
                "mouse_event_new",
            )?;
            (encoder, event)
        };
        Ok(Self { event, encoder })
    }

    pub(crate) fn encode(&mut self, term: &OwnedTerminal, params: MouseEncodeParams) -> Vec<u8> {
        let cell_width = params.cell_width.max(1);
        let cell_height = params.cell_height.max(1);
        let size = GhosttyMouseEncoderSize {
            size: std::mem::size_of::<GhosttyMouseEncoderSize>(),
            screen_width: u32::from(params.columns).saturating_mul(cell_width),
            screen_height: u32::from(params.rows).saturating_mul(cell_height),
            cell_width,
            cell_height,
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        let action = match params.action {
            MouseKind::Press => GHOSTTY_MOUSE_ACTION_PRESS,
            MouseKind::Release => GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseKind::Move => GHOSTTY_MOUSE_ACTION_MOTION,
        };
        let button = match params.button {
            None | Some(MouseBtn::None) => None,
            Some(MouseBtn::Left) => Some(GHOSTTY_MOUSE_BUTTON_LEFT),
            Some(MouseBtn::Right) => Some(GHOSTTY_MOUSE_BUTTON_RIGHT),
            Some(MouseBtn::Middle) => Some(GHOSTTY_MOUSE_BUTTON_MIDDLE),
            Some(MouseBtn::WheelUp) => Some(GHOSTTY_MOUSE_BUTTON_FOUR),
            Some(MouseBtn::WheelDown) => Some(GHOSTTY_MOUSE_BUTTON_FIVE),
            Some(MouseBtn::WheelLeft) => Some(GHOSTTY_MOUSE_BUTTON_SIX),
            Some(MouseBtn::WheelRight) => Some(GHOSTTY_MOUSE_BUTTON_SEVEN),
        };
        let mods = params.mods & VALID_MODS;
        let position = GhosttyMousePosition {
            x: sanitize_px(params.x_px),
            y: sanitize_px(params.y_px),
        };

        let mut buf = [0u8; 64];
        let mut written = 0usize;
        let enc = self.encoder.as_ptr();
        let ev = self.event.as_ptr();
        // SAFETY: `enc`, `ev`, and `term` are live handles (`&mut self` serializes access); `size`
        // has `size` initialized and non-zero cell dimensions for `GHOSTTY_MOUSE_ENCODER_OPT_SIZE`;
        // `action`, `button`, and `mods` come from closed Rust enums/masked bits; `position` holds
        // finite coordinates in `[0.0, MAX_MOUSE_PX]`; `buf` and `&mut written` are valid stack
        // storage.
        #[allow(unsafe_code)]
        let rc = unsafe {
            ffi::ghostty_mouse_encoder_setopt_from_terminal(enc, term.as_ptr());
            ffi::ghostty_mouse_encoder_setopt(
                enc,
                GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
                (&size as *const GhosttyMouseEncoderSize).cast(),
            );
            ffi::ghostty_mouse_event_set_action(ev, action);
            match button {
                Some(b) => ffi::ghostty_mouse_event_set_button(ev, b),
                None => ffi::ghostty_mouse_event_clear_button(ev),
            }
            ffi::ghostty_mouse_event_set_mods(ev, mods);
            ffi::ghostty_mouse_event_set_position(ev, position);
            ffi::ghostty_mouse_encoder_encode(
                enc,
                ev,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
                &mut written,
            )
        };
        if rc == GHOSTTY_SUCCESS && written > 0 && written <= buf.len() {
            buf[..written].to_vec()
        } else {
            Vec::new()
        }
    }
}

/// Encodes paste payload `text` via `ghostty_paste_encode`, retrying once with a resized output
/// buffer if `GHOSTTY_OUT_OF_SPACE` is returned. Fails closed with an empty `Vec` if encoding
/// fails, overflows, or cannot allocate so raw unsanitized bytes are never returned.
pub(crate) fn encode_paste(text: &str, bracketed: bool) -> Vec<u8> {
    let mut mutable_in = text.as_bytes().to_vec();
    let Some(initial_len) = mutable_in.len().checked_add(32) else {
        return Vec::new();
    };
    let mut out = vec![0u8; initial_len];
    let (rc, written) = try_encode_paste(&mut mutable_in, &mut out, bracketed);
    if rc == GHOSTTY_OUT_OF_SPACE && written > out.len() {
        let Some(retry_len) = written.checked_add(16) else {
            return Vec::new();
        };
        if out.try_reserve(retry_len - out.len()).is_err() {
            return Vec::new();
        }
        let mut retry_in = text.as_bytes().to_vec();
        out.resize(retry_len, 0);
        let (rc2, written2) = try_encode_paste(&mut retry_in, &mut out, bracketed);
        if rc2 == GHOSTTY_SUCCESS && written2 <= out.len() {
            out.truncate(written2);
            out
        } else {
            Vec::new()
        }
    } else if rc == GHOSTTY_SUCCESS && written <= out.len() {
        out.truncate(written);
        out
    } else {
        Vec::new()
    }
}

fn try_encode_paste(input: &mut [u8], out: &mut [u8], bracketed: bool) -> (GhosttyResult, usize) {
    let mut written = 0usize;
    // SAFETY: `input` and `out` are disjoint writable Rust slices (`&mut [u8]`) valid for their
    // lengths (`ghostty_paste_encode` mutates `input` in place), and `&mut written` is valid.
    #[allow(unsafe_code)]
    let rc = unsafe {
        ffi::ghostty_paste_encode(
            input.as_mut_ptr().cast::<c_char>(),
            input.len(),
            bracketed,
            out.as_mut_ptr().cast::<c_char>(),
            out.len(),
            &mut written,
        )
    };
    (rc, written)
}

/// Reports whether `text` is free of unsafe control sequences per `ghostty_paste_is_safe`.
pub(crate) fn is_paste_safe(text: &str) -> bool {
    // SAFETY: `str::as_ptr` is always non-null and valid for `text.len()` readable bytes.
    #[allow(unsafe_code)]
    unsafe {
        ffi::ghostty_paste_is_safe(text.as_ptr().cast::<c_char>(), text.len())
    }
}
