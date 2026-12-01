//! Key, mouse, and paste encoding plus VT/plain-text serialization for [`VtCore`].

use std::ffi::{c_char, c_int};

use crate::core::VtCore;
use crate::ffi::{self, *};
use crate::types::{KeyAction, KeyInput, MouseBtn, MouseInput, MouseKind};

impl VtCore {
    pub fn encode_key(&mut self, input: &KeyInput) -> Vec<u8> {
        if input.cmd
            && !input.ctrl
            && !input.alt
            && !input.shift
            && input.key == GhosttyKey::Backspace
            && input.action != KeyAction::Release
        {
            return vec![0x15];
        }
        let mut mods: GhosttyMods = 0;
        if input.shift {
            mods |= GHOSTTY_MODS_SHIFT;
        }
        if input.ctrl {
            mods |= GHOSTTY_MODS_CTRL;
        }
        if input.alt {
            mods |= GHOSTTY_MODS_ALT;
        }
        if input.cmd {
            mods |= GHOSTTY_MODS_SUPER;
        }
        let action: c_int = match input.action {
            KeyAction::Release => GHOSTTY_KEY_ACTION_RELEASE,
            KeyAction::Press => GHOSTTY_KEY_ACTION_PRESS,
            KeyAction::Repeat => GHOSTTY_KEY_ACTION_REPEAT,
        };
        let text = input.text.as_deref().unwrap_or("");
        let utf8_bytes = text.as_bytes();
        // Mark Shift as consumed when it produces printable UTF-8 text (e.g. Shift+P -> "P",
        // Shift+1 -> "!", Shift+Space -> " ") so Kitty `disambiguate` mode emits the text
        // instead of a CSI u sequence. Ctrl/Alt/Super chords still retain those modifiers in
        // `effective_mods`, non-printable keys pass empty/control text, and `report_all` mode
        // still encodes with `all_mods`.
        let consumed_mods: GhosttyMods = if input.shift
            && !text.is_empty()
            && !text.chars().any(char::is_control)
        {
            GHOSTTY_MODS_SHIFT
        } else {
            0
        };
        let unshifted = input.unshifted_codepoint.unwrap_or_else(|| {
            text.chars()
                .next()
                .map_or(0, |c| c.to_ascii_lowercase() as u32)
        });
        // SAFETY: `self.key_encoder`, `self.key_event`, and `self.term` were created in
        // `VtCore::new` and are freed only in `Drop`. `opt_alt` matches `GhosttyOptionAsAlt`,
        // `utf8_bytes` stays alive through `ghostty_key_encoder_encode` (and `key_event` is
        // overwritten on every call and never dereferences `utf8` on free), and `buf`/`written`
        // are valid writable stack storage.
        unsafe {
            ffi::ghostty_key_encoder_setopt_from_terminal(self.key_encoder, self.term);
            // Taking the terminal's options resets Option-as-Alt to Ghostty's default (off), and on
            // macOS that drops the Esc an Alt chord (Option as Meta) sends: Option+B wrote "b".
            let opt_alt = GHOSTTY_OPTION_AS_ALT_TRUE;
            ffi::ghostty_key_encoder_setopt(self.key_encoder, GHOSTTY_KEY_ENCODER_OPT_MACOS_OPTION_AS_ALT, (&opt_alt as *const c_int).cast());
            ffi::ghostty_key_event_set_action(self.key_event, action);
            ffi::ghostty_key_event_set_key(self.key_event, input.key);
            ffi::ghostty_key_event_set_mods(self.key_event, mods);
            ffi::ghostty_key_event_set_consumed_mods(self.key_event, consumed_mods);
            ffi::ghostty_key_event_set_composing(self.key_event, false);
            if utf8_bytes.is_empty() {
                ffi::ghostty_key_event_set_utf8(self.key_event, std::ptr::null(), 0);
            } else {
                ffi::ghostty_key_event_set_utf8(
                    self.key_event,
                    utf8_bytes.as_ptr().cast::<c_char>(),
                    utf8_bytes.len(),
                );
            }
            ffi::ghostty_key_event_set_unshifted_codepoint(self.key_event, unshifted);
            let mut buf = [0u8; 128];
            let mut written = 0usize;
            let rc = ffi::ghostty_key_encoder_encode(
                self.key_encoder,
                self.key_event,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
                &mut written,
            );
            if rc == GHOSTTY_SUCCESS && written > 0 {
                buf[..written].to_vec()
            } else {
                Vec::new()
            }
        }
    }

    pub fn encode_mouse(&mut self, input: MouseInput) -> Vec<u8> {
        let mut mods: GhosttyMods = 0;
        if input.shift {
            mods |= GHOSTTY_MODS_SHIFT;
        }
        if input.ctrl {
            mods |= GHOSTTY_MODS_CTRL;
        }
        if input.alt {
            mods |= GHOSTTY_MODS_ALT;
        }
        if input.cmd {
            mods |= GHOSTTY_MODS_SUPER;
        }
        let action = match input.kind {
            MouseKind::Press => GHOSTTY_MOUSE_ACTION_PRESS,
            MouseKind::Release => GHOSTTY_MOUSE_ACTION_RELEASE,
            MouseKind::Move => GHOSTTY_MOUSE_ACTION_MOTION,
        };
        let btn = match input.button {
            MouseBtn::None => None,
            MouseBtn::Left => Some(GHOSTTY_MOUSE_BUTTON_LEFT),
            MouseBtn::Right => Some(GHOSTTY_MOUSE_BUTTON_RIGHT),
            MouseBtn::Middle => Some(GHOSTTY_MOUSE_BUTTON_MIDDLE),
            MouseBtn::WheelUp => Some(GHOSTTY_MOUSE_BUTTON_FOUR),
            MouseBtn::WheelDown => Some(GHOSTTY_MOUSE_BUTTON_FIVE),
            MouseBtn::WheelLeft => Some(GHOSTTY_MOUSE_BUTTON_SIX),
            MouseBtn::WheelRight => Some(GHOSTTY_MOUSE_BUTTON_SEVEN),
        };
        let cb_size = self.cb().size;
        let size = GhosttyMouseEncoderSize {
            size: std::mem::size_of::<GhosttyMouseEncoderSize>(),
            screen_width: u32::from(cb_size.columns) * cb_size.cell_width.max(1),
            screen_height: u32::from(cb_size.rows) * cb_size.cell_height.max(1),
            cell_width: cb_size.cell_width.max(1),
            cell_height: cb_size.cell_height.max(1),
            padding_top: 0,
            padding_bottom: 0,
            padding_right: 0,
            padding_left: 0,
        };
        // SAFETY: `self.mouse_encoder`, `self.mouse_event`, and `self.term` were created in
        // `VtCore::new` and are freed only in `Drop`. `size` has its `size` field initialized and
        // non-zero cell dimensions for `GHOSTTY_MOUSE_ENCODER_OPT_SIZE`, and `buf`/`written` are
        // valid writable stack storage.
        unsafe {
            ffi::ghostty_mouse_encoder_setopt_from_terminal(self.mouse_encoder, self.term);
            ffi::ghostty_mouse_encoder_setopt(
                self.mouse_encoder,
                GHOSTTY_MOUSE_ENCODER_OPT_SIZE,
                (&size as *const GhosttyMouseEncoderSize).cast(),
            );
            ffi::ghostty_mouse_event_set_action(self.mouse_event, action);
            match btn {
                Some(b) => ffi::ghostty_mouse_event_set_button(self.mouse_event, b),
                None => ffi::ghostty_mouse_event_clear_button(self.mouse_event),
            }
            ffi::ghostty_mouse_event_set_mods(self.mouse_event, mods);
            ffi::ghostty_mouse_event_set_position(
                self.mouse_event,
                GhosttyMousePosition {
                    x: input.x_px.max(0.0),
                    y: input.y_px.max(0.0),
                },
            );
            let mut buf = [0u8; 64];
            let mut written = 0usize;
            let rc = ffi::ghostty_mouse_encoder_encode(
                self.mouse_encoder,
                self.mouse_event,
                buf.as_mut_ptr().cast::<c_char>(),
                buf.len(),
                &mut written,
            );
            if rc == GHOSTTY_SUCCESS && written > 0 {
                buf[..written].to_vec()
            } else {
                Vec::new()
            }
        }
    }

    pub fn encode_paste(&self, text: &str) -> Vec<u8> {
        if text.is_empty() {
            return Vec::new();
        }
        let bracketed = self.mode_enabled(GHOSTTY_MODE_BRACKETED_PASTE);
        // Windows clipboard text uses CRLF for one break. Ghostty maps an unbracketed LF
        // to CR; passing it the pair would therefore send two Enters. Fold just pairs,
        // before framing (also for bracketed pastes), not consecutive independent breaks.
        let normalized;
        let text = if text.contains("\r\n") {
            normalized = text.replace("\r\n", "\r");
            normalized.as_str()
        } else { text };
        let mut mutable_in = text.as_bytes().to_vec();
        let mut out = vec![0u8; mutable_in.len() + 32];
        let mut written = 0usize;
        // SAFETY: `mutable_in` and `out` are distinct writable heap buffers of the passed
        // lengths (`ghostty_paste_encode` mutates `data` in place), and `&mut written` is valid.
        let rc = unsafe {
            ffi::ghostty_paste_encode(
                mutable_in.as_mut_ptr().cast::<c_char>(),
                mutable_in.len(),
                bracketed,
                out.as_mut_ptr().cast::<c_char>(),
                out.len(),
                &mut written,
            )
        };
        if rc == GHOSTTY_OUT_OF_SPACE && written > out.len() {
            let mut retry_in = text.as_bytes().to_vec();
            out.resize(written + 16, 0);
            // SAFETY: `retry_in` and the resized `out` are distinct writable heap buffers of the
            // passed lengths, and `&mut written` is a valid out-pointer.
            if unsafe {
                ffi::ghostty_paste_encode(
                    retry_in.as_mut_ptr().cast::<c_char>(),
                    retry_in.len(),
                    bracketed,
                    out.as_mut_ptr().cast::<c_char>(),
                    out.len(),
                    &mut written,
                )
            } == GHOSTTY_SUCCESS
            {
                out.truncate(written);
                return out;
            }
        }
        if rc == GHOSTTY_SUCCESS {
            out.truncate(written);
            out
        } else {
            text.as_bytes().to_vec()
        }
    }

    pub fn is_paste_safe(text: &str) -> bool {
        // SAFETY: `str::as_ptr` is always non-null and valid for `text.len()` readable bytes.
        unsafe { ffi::ghostty_paste_is_safe(text.as_ptr().cast::<c_char>(), text.len()) }
    }

    pub fn serialize_vt(&self) -> Vec<u8> {
        self.format_with(GhosttyFormatterTerminalOptions::vt_full())
    }

    /// Serializes terminal state to VT escape sequences, capping scrollback at `max_scrollback` rows
    /// (matching OpenCode Desktop's 2,000-line persistence cap) while keeping full viewport + styles.
    pub fn serialize_vt_capped(&self, max_scrollback: usize) -> Vec<u8> {
        let mut sb = GhosttyTerminalScrollbar::default();
        let cols = self.cb().size.columns.max(1);
        // SAFETY: `self.term` was created in `VtCore::new` and is freed only in `Drop`, and
        // `&mut sb` matches `GhosttyTerminalScrollbar*` for `GHOSTTY_TERMINAL_DATA_SCROLLBAR`.
        let ok = unsafe {
            ffi::ghostty_terminal_get(
                self.term,
                GHOSTTY_TERMINAL_DATA_SCROLLBAR,
                (&mut sb as *mut GhosttyTerminalScrollbar).cast(),
            ) == GHOSTTY_SUCCESS
        };
        let keep = (max_scrollback as u64).saturating_add(sb.len.max(1));
        if ok && sb.total > keep {
            let start_row = sb.total.saturating_sub(keep) as u32;
            let end_row = sb.total.saturating_sub(1) as u32;
            let mut sref = GhosttyGridRef::default();
            let mut eref = GhosttyGridRef::default();
            // SAFETY: `self.term` is live and `sref` is initialized with `size_of::<GhosttyGridRef>()`.
            let ok_s = unsafe {
                ffi::ghostty_terminal_grid_ref(
                    self.term,
                    GhosttyPoint::new(GHOSTTY_POINT_TAG_SCREEN, 0, start_row),
                    &mut sref,
                ) == GHOSTTY_SUCCESS
            };
            // SAFETY: `self.term` is live and `eref` is initialized with `size_of::<GhosttyGridRef>()`.
            let ok_e = unsafe {
                ffi::ghostty_terminal_grid_ref(
                    self.term,
                    GhosttyPoint::new(GHOSTTY_POINT_TAG_SCREEN, cols.saturating_sub(1), end_row),
                    &mut eref,
                ) == GHOSTTY_SUCCESS
            };
            if ok_s && ok_e {
                let sel = GhosttySelection {
                    size: std::mem::size_of::<GhosttySelection>(),
                    start: sref,
                    end: eref,
                    rectangle: false,
                };
                let mut opts = GhosttyFormatterTerminalOptions::vt_full();
                opts.selection = &sel;
                let capped = self.format_with(opts);
                if !capped.is_empty() {
                    return capped;
                }
            }
        }
        self.serialize_vt()
    }

    pub fn format_plain(&self) -> String {
        String::from_utf8_lossy(&self.format_with(GhosttyFormatterTerminalOptions::plain_trimmed()))
            .into_owned()
    }

    fn format_with(&self, opts: GhosttyFormatterTerminalOptions) -> Vec<u8> {
        let mut fmt: GhosttyFormatter = std::ptr::null_mut();
        // SAFETY: `self.term` is live (and outlives `fmt`, which is freed before return),
        // `opts.selection` is either null or a live `GhosttySelection` with fresh grid refs from
        // `self.term` with no intervening mutation, and `NULL` selects the default allocator.
        // On success with non-null `ptr`, `ptr` owns `len` bytes from the default allocator that
        // are copied before releasing once via `ghostty_free(NULL, ptr, len)`.
        unsafe {
            if ffi::ghostty_formatter_terminal_new(std::ptr::null(), &mut fmt, self.term, opts)
                != GHOSTTY_SUCCESS
                || fmt.is_null()
            {
                return Vec::new();
            }
            let mut ptr: *mut u8 = std::ptr::null_mut();
            let mut len = 0usize;
            let rc = ffi::ghostty_formatter_format_alloc(fmt, std::ptr::null(), &mut ptr, &mut len);
            ffi::ghostty_formatter_free(fmt);
            if rc != GHOSTTY_SUCCESS || ptr.is_null() {
                return Vec::new();
            }
            let out = std::slice::from_raw_parts(ptr, len).to_vec();
            ffi::ghostty_free(std::ptr::null(), ptr, len);
            out
        }
    }
}
