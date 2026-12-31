//! Keys from the app as CEF key events.

use std::sync::atomic::{AtomicI32, Ordering};

use cef::{BrowserHost, ImplBrowserHost, KeyEvent, KeyEventType, sys};

use crate::handlers::{ascii_vk, event_flag, mac_key_code, native_key_code};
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

/// A macOS editing chord, as the `Input.dispatchKeyEvent` fields that name its key and command.
struct MacEditChord {
    key: &'static str,
    code: &'static str,
    command: &'static str,
    /// CDP modifier bits: Ctrl 2, Meta 4, Shift 8.
    modifiers: u8,
}

/// The AppKit editing command (`StandardKeyBinding.dict`) for a chord Blink has no binding for.
///
/// In a windowed browser AppKit resolves these chords and Chromium attaches the command to the key
/// event. Off-screen CEF has no `NSView` to do that, and Blink's own table leaves them out on macOS.
fn mac_edit_chord(key: &str, modifiers: u32) -> Option<MacEditChord> {
    let shift_flag = event_flag(sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN);
    let ctrl = event_flag(sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN);
    let cmd = event_flag(sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN);
    let shift = modifiers & shift_flag != 0;
    let held = modifiers & !shift_flag;
    let (key, code, command) = if held == cmd {
        match (key, shift) {
            ("Backspace", false) => ("Backspace", "Backspace", "deleteToBeginningOfLine"),
            ("ArrowLeft", false) => ("ArrowLeft", "ArrowLeft", "moveToLeftEndOfLine"),
            ("ArrowLeft", true) => ("ArrowLeft", "ArrowLeft", "moveToLeftEndOfLineAndModifySelection"),
            ("ArrowRight", false) => ("ArrowRight", "ArrowRight", "moveToRightEndOfLine"),
            ("ArrowRight", true) => ("ArrowRight", "ArrowRight", "moveToRightEndOfLineAndModifySelection"),
            ("ArrowUp", false) => ("ArrowUp", "ArrowUp", "moveToBeginningOfDocument"),
            ("ArrowUp", true) => ("ArrowUp", "ArrowUp", "moveToBeginningOfDocumentAndModifySelection"),
            ("ArrowDown", false) => ("ArrowDown", "ArrowDown", "moveToEndOfDocument"),
            ("ArrowDown", true) => ("ArrowDown", "ArrowDown", "moveToEndOfDocumentAndModifySelection"),
            _ => return None,
        }
    } else if held == ctrl {
        match (key, shift) {
            ("a" | "A", false) => ("a", "KeyA", "moveToBeginningOfParagraph"),
            ("a" | "A", true) => ("A", "KeyA", "moveToBeginningOfParagraphAndModifySelection"),
            ("e" | "E", false) => ("e", "KeyE", "moveToEndOfParagraph"),
            ("e" | "E", true) => ("E", "KeyE", "moveToEndOfParagraphAndModifySelection"),
            _ => return None,
        }
    } else {
        return None;
    };
    let held_bit = if held == cmd { 4 } else { 2 };
    let shift_bit = if shift { 8 } else { 0 };
    Some(MacEditChord { key, code, command, modifiers: held_bit | shift_bit })
}

/// Sends the key-down `ev`, on macOS with the editing command AppKit would attach to it.
///
/// CEF's `KeyEvent` cannot carry a command, so those chords go through `Input.dispatchKeyEvent`.
/// Blink runs the command as the keydown's default action, so a page can still cancel it.
fn send_key_down(host: &BrowserHost, next_cdp_id: &AtomicI32, key: &str, ev: &KeyEvent) {
    if cfg!(target_os = "macos")
        && let Some(chord) = mac_edit_chord(key, ev.modifiers)
    {
        let raw = serde_json::json!({
            "id": next_cdp_id.fetch_add(1, Ordering::Relaxed),
            "method": "Input.dispatchKeyEvent",
            "params": {
                "type": "rawKeyDown",
                "modifiers": chord.modifiers,
                "key": chord.key,
                "code": chord.code,
                "windowsVirtualKeyCode": ev.windows_key_code,
                "nativeVirtualKeyCode": ev.native_key_code,
                "commands": [chord.command],
            },
        })
        .to_string();
        if host.send_dev_tools_message(Some(raw.as_bytes())) == 1 {
            return;
        }
    }
    with_synthetic_current_event(|| host.send_key_event(Some(ev)));
}

pub fn send_key(
    host: &BrowserHost,
    next_cdp_id: &AtomicI32,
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
                send_key_down(host, next_cdp_id, ch.encode_utf8(&mut [0; 4]), &raw_down);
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
    if down {
        send_key_down(host, next_cdp_id, name, &ev);
    } else {
        with_synthetic_current_event(|| host.send_key_event(Some(&ev)));
    }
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
