//! Localized multi-stroke chord formatting and active-command dispatch bridge.
//!
//! Sequence parsing (`rune::KeySequence`, `rune::KeyBindings`), chord routing (`rune::Keymap`),
//! pending-sequence state (`rune::ChordMachine`), continuation hints
//! (`rune::Keymap::pending_continuations_in`), and exact/prefix conflict checks
//! (`rune::Keymap::detect_conflicts`) all live upstream in `rune`.

use std::cell::RefCell;

use rune::Chord;

/// Maximum strokes offered by Settings › Shortcuts' `+` button (`MAX_CHORD_STROKES`).
pub const MAX_STROKES: usize = 4;

/// How a stroke sequence reads (`formatKeybind`): its strokes' localized labels joined by spaces
/// (`"Ctrl+K Ctrl+C"`, `"Strg+K Strg+C"`).
pub fn label(strokes: &[Chord]) -> String {
    match strokes {
        [] => String::new(),
        [one] => super::label(*one),
        [first, rest @ ..] => {
            let mut out = super::label(*first);
            out.reserve(rest.len() * 8);
            for chord in rest {
                out.push(' ');
                out.push_str(&super::label(*chord));
            }
            out
        }
    }
}

/// How a stroke sequence reads in a sentence: its strokes formatted with [`super::sentence`] and
/// joined by spaces (`"Ctrl+Enter"`, `"Ctrl+K Ctrl+Enter"`).
pub fn sentence(strokes: &[Chord]) -> String {
    match strokes {
        [] => String::new(),
        [one] => super::sentence(*one),
        [first, rest @ ..] => {
            let mut out = super::sentence(*first);
            out.reserve(rest.len() * 8);
            for chord in rest {
                out.push(' ');
                out.push_str(&super::sentence(*chord));
            }
            out
        }
    }
}

/// A stroke sequence's localized keycaps (`formatKeybindParts`): one per key for a single stroke,
/// or one formatted stroke label per step for a multi-stroke chord (`["⌘K", "⌘C"]`).
pub fn caps(strokes: &[Chord]) -> Vec<String> {
    match strokes {
        [one] => super::caps(*one),
        many => many.iter().map(|c| super::label(*c)).collect(),
    }
}

/// The chord command `id`'s labels show: its keybind's first combo, when that is a multi-stroke
/// sequence.
pub fn first(id: &str) -> Option<Vec<Chord>> {
    super::overrides::first_chord(id)
}

thread_local! {
    /// The command whose chord just finished, and its matched final stroke, while its key runs
    /// through the key handlers.
    static FIRED: RefCell<Option<(String, Option<Chord>)>> = const { RefCell::new(None) };
}

/// Runs `f` with command `id` fired: every `Bind::matches` answers for `id` alone, whatever
/// key it is asked about, so the handler that owns the command runs it as its own shortcut would.
pub fn with_fired<R>(id: &str, f: impl FnOnce() -> R) -> R {
    with_fired_chord(id, None, f)
}

/// Like [`with_fired`], also exposing the matched final stroke (`chord`) via [`fired_chord`] so
/// handlers receiving a synthetic stand-in key still know which stroke triggered the command.
pub fn with_fired_chord<R>(id: &str, chord: Option<Chord>, f: impl FnOnce() -> R) -> R {
    let before = FIRED.with(|fired| fired.replace(Some((id.to_owned(), chord))));
    let out = f();
    FIRED.with(|fired| *fired.borrow_mut() = before);
    out
}

/// While a chord's command is fired ([`with_fired`]): whether it is `id`. `None` otherwise.
pub fn fired_is(id: &str) -> Option<bool> {
    FIRED.with(|fired| fired.borrow().as_ref().map(|(f, _)| f == id))
}

/// While a chord's command is fired ([`with_fired_chord`]): the matched final stroke if `id`
/// matches, else `None`.
pub fn fired_chord(id: &str) -> Option<Chord> {
    FIRED.with(|fired| fired.borrow().as_ref().filter(|(f, _)| f == id).and_then(|(_, c)| *c))
}
