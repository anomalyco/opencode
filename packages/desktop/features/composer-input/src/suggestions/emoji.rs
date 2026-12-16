//! Like the `@` trigger in `packages/app/src/composer/suggestions/machine.ts`
//! (`inputChanged`), search from a word boundary to the caret and keep focus in
//! the editor. Picking a tile replaces the colon and query with plain Unicode.
mod view;
pub use view::view;

use emojis::Emoji;
use rune::{Key, KeyEvent, TextEdit};

use super::machine::{Active, Key as Action, List};

const COLUMNS: usize = 8;

#[derive(Clone, Debug, PartialEq)]
pub struct Picker {
    pub(super) list: List,
    pub(super) items: Box<[&'static Emoji]>,
}

impl Picker {
    pub fn active(&self) -> Option<&str> {
        self.list.active.id()
    }

    pub(super) fn new(query: &str) -> Option<Box<Self>> {
        let items = matches(query);
        let active = Active::First(items.first()?.as_str().to_owned());
        let list = List { query: query.to_owned(), active };
        Some(Box::new(Self { list, items: items.into_boxed_slice() }))
    }

    pub(super) fn glyph(&self, id: &str) -> Option<&'static str> {
        self.items.iter().find(|e| e.as_str() == id).map(|e| e.as_str())
    }

    pub(super) fn navigate(&mut self, delta: i64) -> Option<String> {
        // Switchblade's emoji_grid_move: horizontal movement flows across rows;
        // vertical movement preserves the column and clamps onto a short last row.
        let at = self.items.iter().position(|e| Some(e.as_str()) == self.active())?;
        let last = self.items.len() - 1;
        let next = if delta.unsigned_abs() == COLUMNS as u64 {
            let row = (at / COLUMNS).saturating_add_signed(delta.signum() as isize).min(last / COLUMNS);
            (row * COLUMNS + at % COLUMNS).min(last)
        } else {
            at.saturating_add_signed(delta as isize).min(last)
        };
        let id = self.items[next].as_str().to_owned();
        self.list.active = Active::Chosen(id.clone());
        Some(id)
    }
}

/// Only at a word boundary. In particular, leave URLs, times, Rust paths, shell commands
/// and ordinary punctuation alone. A closing colon is accepted for exact shortcodes.
pub(super) fn trigger(edit: &TextEdit) -> Option<&str> {
    let (lo, hi) = edit.range();
    if lo != hi || edit.is_composing() { return None; }
    let before = edit.text.get(..hi)?;
    // Up to 64 ASCII search characters, two colons and the preceding boundary.
    let tail = &before[before.floor_char_boundary(before.len().saturating_sub(67))..];
    let token = tail.rsplit_once(char::is_whitespace).map_or(tail, |(_, tail)| tail).strip_prefix(':')?;
    let code = token.strip_suffix(':').unwrap_or(token);
    if token == ":" || code.len() > 64 || !code.bytes().all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'+')) {
        return None;
    }
    let start = hi - token.len() - 1;
    if edit.pills().any(|(r, _)| r.start < hi && r.end > start) { return None; }
    Some(token)
}

pub(super) fn insert(edit: &mut TextEdit, token: &str, glyph: &str) {
    if trigger(edit) != Some(token) { return; }
    let end = edit.range().1;
    edit.set_selection(end - token.len() - 1, end);
    edit.insert(glyph);
}

// Common Slack names that differ from the GitHub shortcodes in the Unicode catalog.
const ALIASES: &[(&str, &str)] = &[
    ("rolling_on_the_floor_laughing", "🤣"), ("thinking_face", "🤔"), ("face_with_tears_of_joy", "😂"),
    ("party_popper", "🎉"), ("thumbs_up", "👍"), ("thumbs_down", "👎"), ("red_heart", "❤️"),
    ("slightly_smiling_face", "🙂"), ("sweat_smile", "😅"), ("skull_and_crossbones", "☠️"),
];

pub(super) fn exact(code: &str) -> Option<&'static str> {
    emojis::get_by_shortcode(&code.to_ascii_lowercase()).map(Emoji::as_str)
        .or_else(|| ALIASES.iter().find(|(name, _)| name.eq_ignore_ascii_case(code)).map(|&(_, glyph)| glyph))
}

fn matches(query: &str) -> Vec<&'static Emoji> {
    let needle = query.to_ascii_lowercase();
    // Keep the picker within the emoji set rendered by the desktop fonts. Newer
    // entries (e.g. Emoji 17's distorted face) otherwise appear as missing glyphs.
    let catalog = emojis::iter().filter(|e| e.emoji_version() <= emojis::EmojiVersion::new(16, 0));
    if needle.is_empty() {
        return catalog.collect();
    }
    let needle = needle.as_str();
    let exact = exact(needle);
    let mut hits = Vec::new();
    for e in catalog {
        let rank = if exact == Some(e.as_str()) || e.as_str() == needle || e.name() == needle {
            0
        } else if e.shortcodes().any(|s| s.starts_with(needle)) {
            1
        } else if e.name().starts_with(needle) || ALIASES.iter().any(|&(name, glyph)| glyph == e.as_str() && name.starts_with(needle)) {
            2
        } else if e.shortcodes().any(|s| s.contains(needle)) || e.name().contains(needle) {
            3
        } else {
            continue;
        };
        hits.push((rank, e));
    }
    hits.sort_by_key(|(rank, _)| *rank);
    hits.into_iter().map(|(_, e)| e).collect()
}

pub(super) fn grid_key(key: Action, ev: &KeyEvent) -> Action {
    if ev.mods.cmd || ev.mods.ctrl || ev.mods.shift || ev.mods.alt || ev.mods.logo {
        return key;
    }
    match ev.key {
        Key::Up => Action::Step(-(COLUMNS as i64)),
        Key::Down => Action::Step(COLUMNS as i64),
        Key::Left => Action::Step(-1),
        Key::Right => Action::Step(1),
        _ => key,
    }
}
