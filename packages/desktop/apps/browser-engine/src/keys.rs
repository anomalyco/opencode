//! Keys from the app as CEF key events.

use cef::{BrowserHost, ImplBrowserHost, KeyEvent, KeyEventType, sys};
#[cfg(target_os = "macos")]
use serde_json::{Value, json};

use crate::handlers::{ascii_vk, mac_key_code, native_key_code};
#[cfg(target_os = "macos")]
use crate::wire::{MOD_CMD, MOD_CTRL, MOD_SHIFT};
use crate::with_synthetic_current_event;

struct NamedKey {
    vk: i32,
    mac_code: i32,
    /// Non-zero AppKit `NSEvent` UTF-16 code unit (`NS*FunctionKey` / control char).
    ///
    /// CEF's macOS `SendKeyEvent` (`CefBrowserPlatformDelegateNativeMac::TranslateWebKeyEvent`)
    /// treats `character == 0 && unmodified_character == 0` as `NSEventTypeFlagsChanged`,
    /// ignoring `KEYEVENT_KEYUP` so Chromium's `ui::IsKeyUpEvent` maps both press and release
    /// of non-modifier keys to `keydown` (firing shortcuts twice and never firing `keyup`).
    mac_char: u16,
    /// Character for a follow-up `KEYEVENT_CHAR` on key-down (`Enter` only).
    char_event: Option<u16>,
}

const fn named(vk: i32, mac_code: i32, mac_char: u16, char_event: Option<u16>) -> NamedKey {
    NamedKey { vk, mac_code, mac_char, char_event }
}

fn named_key(name: &str) -> Option<NamedKey> {
    Some(match name {
        "Enter" => named(0x0D, 36, '\r' as u16, Some('\r' as u16)),
        "Backspace" => named(0x08, 51, 0x007F, None),
        "Delete" => named(0x2E, 117, 0xF728, None),
        "Tab" => named(0x09, 48, '\t' as u16, None),
        "Escape" => named(0x1B, 53, 0x001B, None),
        "ArrowLeft" => named(0x25, 123, 0xF702, None),
        "ArrowRight" => named(0x27, 124, 0xF703, None),
        "ArrowDown" => named(0x28, 125, 0xF701, None),
        "ArrowUp" => named(0x26, 126, 0xF700, None),
        "Home" => named(0x24, 115, 0xF729, None),
        "End" => named(0x23, 119, 0xF72B, None),
        "PageUp" => named(0x21, 116, 0xF72C, None),
        "PageDown" => named(0x22, 121, 0xF72D, None),
        // Windows virtual-key codes 0x70..0x7B; macOS `kVK_F1`..`kVK_F12` and `NSF1..NSF12FunctionKey`.
        "F1" => named(0x70, 122, 0xF704, None),
        "F2" => named(0x71, 120, 0xF705, None),
        "F3" => named(0x72, 99, 0xF706, None),
        "F4" => named(0x73, 118, 0xF707, None),
        "F5" => named(0x74, 96, 0xF708, None),
        "F6" => named(0x75, 97, 0xF709, None),
        "F7" => named(0x76, 98, 0xF70A, None),
        "F8" => named(0x77, 100, 0xF70B, None),
        "F9" => named(0x78, 101, 0xF70C, None),
        "F10" => named(0x79, 109, 0xF70D, None),
        "F11" => named(0x7A, 103, 0xF70E, None),
        "F12" => named(0x7B, 111, 0xF70F, None),
        _ => return None,
    })
}

/// Windowless CEF forwards a raw key without the edit commands that Chromium normally gets
/// from AppKit. Attach the command to the keydown so the page can still cancel the default.
#[cfg(target_os = "macos")]
pub(crate) fn mac_edit_key(
    down: bool,
    text: Option<&str>,
    named: Option<&str>,
    mods: u8,
) -> Option<Value> {
    const CMD_SHIFT: u8 = MOD_CMD | MOD_SHIFT;
    let command = match (mods, named, text) {
        (MOD_CMD | CMD_SHIFT, Some("Backspace"), None) => "deleteToBeginningOfLine",
        (MOD_CMD, Some("ArrowLeft"), None) => "moveToLeftEndOfLine",
        (MOD_CMD, Some("ArrowRight"), None) => "moveToRightEndOfLine",
        (MOD_CMD, Some("ArrowUp"), None) => "moveToBeginningOfDocument",
        (MOD_CMD, Some("ArrowDown"), None) => "moveToEndOfDocument",
        (CMD_SHIFT, Some("ArrowLeft"), None) => "moveToLeftEndOfLineAndModifySelection",
        (CMD_SHIFT, Some("ArrowRight"), None) => "moveToRightEndOfLineAndModifySelection",
        (CMD_SHIFT, Some("ArrowUp"), None) => "moveToBeginningOfDocumentAndModifySelection",
        (CMD_SHIFT, Some("ArrowDown"), None) => "moveToEndOfDocumentAndModifySelection",
        (MOD_CTRL, None, Some("a" | "A")) => "moveToBeginningOfParagraph",
        (MOD_CTRL, None, Some("e" | "E")) => "moveToEndOfParagraph",
        _ => return None,
    };
    let (key, code, vk, mac_code) = if let Some(key) = named {
        let spec = named_key(key)?;
        (key, std::borrow::Cow::Borrowed(key), spec.vk, spec.mac_code)
    } else {
        let key = text?;
        let ch = key.chars().next()?;
        (
            key,
            std::borrow::Cow::Owned(format!("Key{}", ch.to_ascii_uppercase())),
            ascii_vk(ch),
            mac_key_code(ch),
        )
    };
    let modifiers = match mods {
        MOD_CTRL => 2,
        MOD_CMD => 4,
        CMD_SHIFT => 4 | 8,
        _ => return None,
    };
    let mut params = json!({
        "type": if down { "rawKeyDown" } else { "keyUp" },
        "key": key,
        "code": code,
        "windowsVirtualKeyCode": vk,
        "nativeVirtualKeyCode": mac_code,
        "modifiers": modifiers,
    });
    if down {
        params["commands"] = json!([command]);
    }
    Some(params)
}

pub fn send_key(
    host: &BrowserHost,
    down: bool,
    text: Option<&str>,
    named: Option<&str>,
    modifiers: u32,
) {
    if let Some(s) = text {
        for ch in s.chars() {
            let vk = ascii_vk(ch);
            let mc = native_key_code(vk, mac_key_code(ch));
            let mut utf16 = [0u16; 2];
            let units: &[u16] = ch.encode_utf16(&mut utf16);
            let mut unmod_utf16 = [0u16; 2];
            let unmod = ch.to_ascii_lowercase().encode_utf16(&mut unmod_utf16)[0];
            if down {
                let raw_down = KeyEvent {
                    type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN),
                    modifiers,
                    windows_key_code: vk,
                    native_key_code: mc,
                    character: units[0],
                    unmodified_character: unmod,
                    ..Default::default()
                };
                with_synthetic_current_event(|| host.send_key_event(Some(&raw_down)));
                for &unit in units {
                    // Windows CEF reads the UTF-16 character from `windows_key_code` (as in
                    // `WM_CHAR`), whereas Linux CEF maps `windows_key_code` through
                    // `XKeysymForWindowsKeyCode` and reads the character from `character`.
                    let char_vk = if cfg!(windows) { i32::from(unit) } else { vk };
                    let chr = KeyEvent {
                        type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
                        modifiers,
                        windows_key_code: char_vk,
                        native_key_code: mc,
                        character: unit,
                        unmodified_character: if units.len() == 1 { unmod } else { unit },
                        ..Default::default()
                    };
                    with_synthetic_current_event(|| host.send_key_event(Some(&chr)));
                }
            } else {
                let up = KeyEvent {
                    type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_KEYUP),
                    modifiers,
                    windows_key_code: vk,
                    native_key_code: mc,
                    character: units[0],
                    unmodified_character: unmod,
                    ..Default::default()
                };
                with_synthetic_current_event(|| host.send_key_event(Some(&up)));
            }
        }
        return;
    }
    let Some(name) = named else { return };
    let Some(spec) = named_key(name) else { return };
    let mc = native_key_code(spec.vk, spec.mac_code);
    let ty = if down {
        sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
    } else {
        sys::cef_key_event_type_t::KEYEVENT_KEYUP
    };
    let key_char = if cfg!(target_os = "macos") {
        spec.mac_char
    } else {
        spec.char_event.unwrap_or(0)
    };
    let ev = KeyEvent {
        type_: KeyEventType::from(ty),
        modifiers,
        windows_key_code: spec.vk,
        native_key_code: mc,
        character: key_char,
        unmodified_character: key_char,
        ..Default::default()
    };
    with_synthetic_current_event(|| host.send_key_event(Some(&ev)));
    if down && let Some(c) = spec.char_event {
        let chr = KeyEvent {
            type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
            modifiers,
            windows_key_code: spec.vk,
            native_key_code: mc,
            character: c,
            unmodified_character: c,
            ..Default::default()
        };
        with_synthetic_current_event(|| host.send_key_event(Some(&chr)));
    }
}
