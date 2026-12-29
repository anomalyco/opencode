//! Protocol key names (`ui.press`, as OpenCode's `KeyCodes` and Kitty names) as Rune key events.

use rune::{Key, KeyEvent, Mods};

use crate::protocol::{Direction, Modifiers};

/// `ui.press`: a named key, else one character. Ctrl with a character is a command chord
/// (`Key::Command`), as Rune reports Ctrl+C off macOS; Space stays text with its modifiers, as Rune
/// reports it. A name that is neither fails rather than being typed.
pub(crate) fn press(key: &str, modifiers: Modifiers) -> Result<KeyEvent, String> {
    let name = lower_name(key);
    let named = match &*name {
        "return" | "enter" | "linefeed" => Some(Key::Enter),
        "tab" => Some(Key::Tab),
        "backspace" => Some(Key::Backspace),
        "delete" | "del" => Some(Key::Delete),
        "insert" | "ins" => Some(Key::Insert),
        "home" => Some(Key::Home),
        "end" => Some(Key::End),
        "pageup" | "pgup" => Some(Key::PageUp),
        "pagedown" | "pgdn" => Some(Key::PageDown),
        "escape" | "esc" => Some(Key::Escape),
        "up" | "arrow_up" | "arrowup" => Some(Key::Up),
        "down" | "arrow_down" | "arrowdown" => Some(Key::Down),
        "left" | "arrow_left" | "arrowleft" => Some(Key::Left),
        "right" | "arrow_right" | "arrowright" => Some(Key::Right),
        "space" | " " => Some(Key::Text(" ".into())),
        _ => name.strip_prefix('f').and_then(|n| n.parse::<u8>().ok()).filter(|n| (1..=24).contains(n)).map(Key::Function),
    };
    let mods = mods(modifiers);
    let mut chars = key.chars();
    let key = match (named, chars.next(), chars.next()) {
        (Some(key), _, _) => key,
        (None, Some(c), None) if mods.cmd => Key::Command(c.to_ascii_lowercase()),
        (None, Some(c), None) if modifiers.shift => Key::Text(c.to_uppercase().collect()),
        (None, Some(c), None) => Key::Text(c.to_string()),
        _ => return Err(format!("ui.press: unknown key {key:?}: expected a key name or one character")),
    };
    Ok(KeyEvent { key, mods })
}

/// `key` lowercased: borrowed when it is ASCII with no capitals (most names), else
/// `to_ascii_lowercase` for ASCII (the same as `to_lowercase` there) or `to_lowercase`.
fn lower_name(key: &str) -> std::borrow::Cow<'_, str> {
    if !key.is_ascii() {
        std::borrow::Cow::Owned(key.to_lowercase())
    } else if key.bytes().any(|b| b.is_ascii_uppercase()) {
        std::borrow::Cow::Owned(key.to_ascii_lowercase())
    } else {
        std::borrow::Cow::Borrowed(key)
    }
}

/// One typed character, as a keyboard sends it.
pub(crate) fn text(c: char) -> KeyEvent {
    KeyEvent { key: Key::Text(c.to_string()), mods: Mods::default() }
}

pub(crate) fn arrow(direction: Direction) -> KeyEvent {
    let key = match direction {
        Direction::Up => Key::Up,
        Direction::Down => Key::Down,
        Direction::Left => Key::Left,
        Direction::Right => Key::Right,
    };
    KeyEvent { key, mods: Mods::default() }
}

pub(crate) fn enter() -> KeyEvent {
    KeyEvent { key: Key::Enter, mods: Mods::default() }
}

/// Ctrl is the primary shortcut modifier off macOS (`cmd` with `ctrl`); on macOS the logo key is.
pub(crate) fn mods(m: Modifiers) -> Mods {
    let mac = cfg!(target_os = "macos");
    Mods { shift: m.shift, cmd: if mac { m.logo } else { m.ctrl }, alt: m.alt, ctrl: m.ctrl, logo: m.logo }
}
