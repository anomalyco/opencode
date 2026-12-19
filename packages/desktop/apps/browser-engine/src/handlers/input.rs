//! CEF modifier flags, wheel delta scaling, and per-OS keyboard code translation.

use cef::sys;

use crate::wire::{MOD_ALT, MOD_CMD, MOD_CTRL, MOD_SHIFT};

/// An event flag as the `u32` CEF's event structs take (the flag enum is `i32` on Windows).
#[allow(clippy::unnecessary_cast)]
pub fn event_flag(flag: sys::cef_event_flags_t) -> u32 {
    flag.0 as u32
}

pub fn cef_mods(bits: u8) -> u32 {
    let mut flags = 0u32;
    if bits & MOD_SHIFT != 0 {
        flags |= event_flag(sys::cef_event_flags_t::EVENTFLAG_SHIFT_DOWN);
    }
    if bits & MOD_CTRL != 0 {
        flags |= event_flag(sys::cef_event_flags_t::EVENTFLAG_CONTROL_DOWN);
    }
    if bits & MOD_ALT != 0 {
        flags |= event_flag(sys::cef_event_flags_t::EVENTFLAG_ALT_DOWN);
    }
    if bits & MOD_CMD != 0 {
        flags |= event_flag(sys::cef_event_flags_t::EVENTFLAG_COMMAND_DOWN);
    }
    flags
}

/// The wheel delta CEF takes for the app's scroll in points: points elsewhere, but on Windows
/// `WHEEL_DELTA` (120) units that CEF turns into the system's lines (or characters, sideways) of
/// 100/3 px each. Converted so the page scrolls by the points the app reports, as on macOS.
#[cfg(not(windows))]
pub fn wheel_delta(dx: f32, dy: f32) -> (f32, f32) {
    (dx, dy)
}

#[cfg(windows)]
pub fn wheel_delta(dx: f32, dy: f32) -> (f32, f32) {
    use windows::Win32::UI::WindowsAndMessaging::{
        SPI_GETWHEELSCROLLCHARS, SPI_GETWHEELSCROLLLINES, SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS,
        SystemParametersInfoW,
    };
    let setting = |action| {
        let mut value = 3u32;
        let read = unsafe {
            SystemParametersInfoW(
                action,
                0,
                Some((&raw mut value).cast()),
                SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
            )
        };
        // WHEEL_PAGESCROLL (u32::MAX) pages instead of lines; keep the default then.
        if read.is_ok() && (1..1000).contains(&value) { value as f32 } else { 3.0 }
    };
    let units = |px: f32, action| {
        if px == 0.0 {
            0.0
        } else {
            px * 120.0 / (setting(action) * 100.0 / 3.0)
        }
    };
    (units(dx, SPI_GETWHEELSCROLLCHARS), units(dy, SPI_GETWHEELSCROLLLINES))
}

/// The key's `native_key_code`: a macOS virtual key code, which gives the page its
/// `KeyboardEvent.code`.
#[cfg(target_os = "macos")]
pub fn native_key_code(_vk: i32, mac: i32) -> i32 {
    mac
}

/// Chromium's Linux keyboard events use XKB keycodes (evdev + 8), including under Ozone.
/// The wire carries logical keys; resolve the US-layout physical key for known keys, and
/// leave the physical code unspecified for text outside that layout.
#[cfg(target_os = "linux")]
pub fn native_key_code(vk: i32, _mac: i32) -> i32 {
    for (row, first) in [(b"1234567890".as_slice(), 10), (b"QWERTYUIOP", 24), (b"ASDFGHJKL", 38), (b"ZXCVBNM", 52)] {
        if let Some(offset) = row.iter().position(|&key| i32::from(key) == vk) {
            return first + offset as i32;
        }
    }
    match vk {
        0x1b => 9, 0xbd => 20, 0xbb => 21, 0x08 => 22, 0x09 => 23,
        0xdb => 34, 0xdd => 35, 0x0d => 36, 0xba => 47, 0xde => 48, 0xc0 => 49,
        0xdc => 51, 0xbc => 59, 0xbe => 60, 0xbf => 61, 0x20 => 65,
        0x24 => 110, 0x26 => 111, 0x21 => 112, 0x25 => 113, 0x27 => 114,
        0x23 => 115, 0x28 => 116, 0x22 => 117, 0x2e => 119,
        0x70..=0x79 => 67 + (vk - 0x70), 0x7a => 95, 0x7b => 96,
        _ => 0,
    }
}

/// CEF `158.0.7+g8900448`'s `GetLegacyUiKeyEvent` (`libcef/browser/key_event_util_aura.cc`)
/// passes `CefKeyEvent::native_key_code` straight to `ui::KeycodeConverter::NativeKeycodeToDomCode`
/// without unpacking a `WM_KEYDOWN` `lParam`, so Windows must return a raw 16-bit scan code
/// (`0x00nn`, or `0xE0nn` for extended keys). `MapVirtualKeyW(..., MAPVK_VK_TO_VSC_EX)` returns
/// unshifted `0x00nn` numpad scan codes for navigation VKs (`VK_PRIOR..=VK_DOWN`, `VK_INSERT`,
/// `VK_DELETE`), so restore the `0xE000` prefix for those keys.
#[cfg(windows)]
pub fn native_key_code(vk: i32, _mac: i32) -> i32 {
    if vk <= 0 {
        return 0;
    }
    use windows::Win32::UI::Input::KeyboardAndMouse::{MAPVK_VK_TO_VSC_EX, MapVirtualKeyW};
    let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC_EX) };
    if scan == 0 {
        return 0;
    }
    if matches!(vk, 0x21..=0x28 | 0x2D | 0x2E) {
        ((scan & 0xFF) | 0xE000) as i32
    } else {
        (scan & 0xFFFF) as i32
    }
}

/// Windows virtual-key code for a character on a US layout, or `0` (`VKEY_UNKNOWN`) so raw
/// codepoints never collide with navigation/media VK codes (e.g. `'('` = `0x28` = `VK_DOWN`).
pub fn ascii_vk(ch: char) -> i32 {
    match ch {
        'a'..='z' | 'A'..='Z' => ch.to_ascii_uppercase() as i32,
        '0' | ')' => 0x30, '1' | '!' => 0x31, '2' | '@' => 0x32, '3' | '#' => 0x33,
        '4' | '$' => 0x34, '5' | '%' => 0x35, '6' | '^' => 0x36, '7' | '&' => 0x37,
        '8' | '*' => 0x38, '9' | '(' => 0x39,
        ' ' => 0x20, '-' | '_' => 0xBD, '=' | '+' => 0xBB, '[' | '{' => 0xDB,
        ']' | '}' => 0xDD, '\\' | '|' => 0xDC, ';' | ':' => 0xBA, '\'' | '"' => 0xDE,
        ',' | '<' => 0xBC, '.' | '>' => 0xBE, '/' | '?' => 0xBF, '`' | '~' => 0xC0,
        _ => 0,
    }
}

pub fn mac_key_code(ch: char) -> i32 {
    match ch.to_ascii_lowercase() {
        'a' => 0, 's' => 1, 'd' => 2, 'f' => 3, 'h' => 4, 'g' => 5, 'z' => 6, 'x' => 7,
        'c' => 8, 'v' => 9, 'b' => 11, 'q' => 12, 'w' => 13, 'e' => 14, 'r' => 15,
        'y' => 16, 't' => 17, '1' | '!' => 18, '2' | '@' => 19, '3' | '#' => 20,
        '4' | '$' => 21, '6' | '^' => 22, '5' | '%' => 23, '=' | '+' => 24, '9' | '(' => 25,
        '7' | '&' => 26, '-' | '_' => 27, '8' | '*' => 28, '0' | ')' => 29, ']' | '}' => 30,
        'o' => 31, 'u' => 32, '[' | '{' => 33, 'i' => 34, 'p' => 35, 'l' => 37, 'j' => 38,
        '\'' | '"' => 39, 'k' => 40, ';' | ':' => 41, '\\' | '|' => 42, ',' | '<' => 43,
        '/' | '?' => 44, 'n' => 45, 'm' => 46, '.' | '>' => 47, ' ' => 49, '`' | '~' => 50,
        _ => 0,
    }
}
