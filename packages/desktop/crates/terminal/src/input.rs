//! Key, mouse, and paste encoding plus VT/plain-text serialization for [`VtCore`].

#![forbid(unsafe_code)]

use crate::core::VtCore;
use crate::ffi::{
    GHOSTTY_MODE_BRACKETED_PASTE, GHOSTTY_MODS_ALT, GHOSTTY_MODS_CTRL, GHOSTTY_MODS_SHIFT,
    GHOSTTY_MODS_SUPER, GhosttyKey, GhosttyMods,
};
use crate::ghostty::TerminalFormat;
use crate::ghostty::encode::{self, KeyEncodeParams, MouseEncodeParams};
use crate::types::{GridPoint, KeyAction, KeyInput, MouseBtn, MouseInput};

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
        let text = input.text.as_deref().unwrap_or("");
        // Mark Shift as consumed when it produces printable UTF-8 text (e.g. Shift+P -> "P",
        // Shift+1 -> "!", Shift+Space -> " ") so Kitty `disambiguate` mode emits the text
        // instead of a CSI u sequence. Ctrl/Alt/Super chords still retain those modifiers in
        // `effective_mods`, non-printable keys pass empty/control text, and `report_all` mode
        // still encodes with `all_mods`.
        let consumed_mods: GhosttyMods =
            if input.shift && !text.is_empty() && !text.chars().any(char::is_control) {
                GHOSTTY_MODS_SHIFT
            } else {
                0
            };
        let unshifted = match input.unshifted_codepoint {
            Some(cp) => char::from_u32(cp),
            None => text.chars().next().map(|c| c.to_ascii_lowercase()),
        };
        self.key.encode(
            &self.term,
            KeyEncodeParams {
                action: input.action,
                key: input.key,
                mods,
                consumed_mods,
                utf8: text,
                unshifted_codepoint: unshifted,
            },
        )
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
        let button = (input.button != MouseBtn::None).then_some(input.button);
        let cb_size = self.cb().size;
        self.mouse.encode(
            &self.term,
            MouseEncodeParams {
                columns: cb_size.columns,
                rows: cb_size.rows,
                cell_width: cb_size.cell_width,
                cell_height: cb_size.cell_height,
                action: input.kind,
                button,
                mods,
                x_px: input.x_px,
                y_px: input.y_px,
            },
        )
    }

    /// Encodes `text` for pasting into the PTY using `libghostty-vt` (applying bracketed-paste
    /// framing and sanitization when `?2004` is active). Fails closed with an empty `Vec` if
    /// encoding fails or overflows so raw unsanitized bytes are never written to the PTY.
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
        } else {
            text
        };
        encode::encode_paste(text, bracketed)
    }

    pub fn is_paste_safe(text: &str) -> bool {
        encode::is_paste_safe(text)
    }

    pub fn serialize_vt(&self) -> Vec<u8> {
        self.term.format(TerminalFormat::VtFull)
    }

    /// Serializes terminal state to VT escape sequences, capping scrollback at `max_scrollback` rows
    /// (matching OpenCode Desktop's 2,000-line persistence cap) while keeping full viewport + styles.
    pub fn serialize_vt_capped(&self, max_scrollback: usize) -> Vec<u8> {
        let cols = self.cb().size.columns.max(1);
        if let Some(sb) = self.term.scrollbar() {
            let keep = (max_scrollback as u64).saturating_add(sb.len.max(1));
            if sb.total > keep {
                let start_row = sb.total.saturating_sub(keep) as u32;
                let end_row = sb.total.saturating_sub(1) as u32;
                let start = GridPoint::Screen {
                    col: 0,
                    row: start_row,
                };
                let end = GridPoint::Screen {
                    col: cols.saturating_sub(1),
                    row: end_row,
                };
                if let Some(sel) = self.term.selection_from_points(start, end, false) {
                    let capped = sel.format_terminal(TerminalFormat::VtFull);
                    if !capped.is_empty() {
                        return capped;
                    }
                }
            }
        }
        self.serialize_vt()
    }

    pub fn format_plain(&self) -> String {
        String::from_utf8_lossy(&self.term.format(TerminalFormat::PlainTrimmed)).into_owned()
    }
}
