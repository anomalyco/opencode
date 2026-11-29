//! Keys from the app as CEF key events.

use cef::{BrowserHost, ImplBrowserHost, KeyEvent, KeyEventType, sys};

use crate::handlers::{ascii_vk, mac_key_code, named_codes, native_key_code};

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
                host.send_key_event(Some(&raw_down));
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
                    host.send_key_event(Some(&chr));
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
                host.send_key_event(Some(&up));
            }
        }
        return;
    }
    let Some(name) = named else { return };
    let Some((vk, mc, ch)) = named_codes(name) else { return };
    let mc = native_key_code(vk, mc);
    let ty = if down {
        sys::cef_key_event_type_t::KEYEVENT_RAWKEYDOWN
    } else {
        sys::cef_key_event_type_t::KEYEVENT_KEYUP
    };
    let ev = KeyEvent {
        type_: KeyEventType::from(ty),
        modifiers,
        windows_key_code: vk,
        native_key_code: mc,
        character: ch.unwrap_or(0),
        unmodified_character: ch.unwrap_or(0),
        ..Default::default()
    };
    host.send_key_event(Some(&ev));
    if down && let Some(c) = ch {
        let chr = KeyEvent {
            type_: KeyEventType::from(sys::cef_key_event_type_t::KEYEVENT_CHAR),
            modifiers,
            windows_key_code: vk,
            native_key_code: mc,
            character: c,
            unmodified_character: c,
            ..Default::default()
        };
        host.send_key_event(Some(&chr));
    }
}
