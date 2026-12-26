//! Scope-aware shortcut conflict detection and sequence comparison for Settings › Shortcuts.

use opencode_i18n::t;
use opencode_ui::keymap::{Bind, KeyScope, all, command_scope, overrides, scopes_overlap};
use rune::{Chord, ChordMod, KeyBindings, KeyPlatform, KeySequence};

use super::cache::{Entry, bindings_equal, keybind_bindings};

/// A listed command whose existing shortcut clashes with a newly recorded sequence and can be
/// narrowed (or cleared to `"none"`) when the user confirms `Replace`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ConflictTarget {
    pub id: String,
    pub title: String,
    pub replacement_spec: String,
}

/// Outcome of checking a candidate sequence against all overlapping bindings.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ConflictCheck {
    None,
    /// At least one clash is an unlisted/hidden built-in or fixed macOS menu item that cannot be
    /// replaced inline; contains deduplicated localized titles for the warning toast.
    Blocked(Vec<String>),
    /// Every clash is a listed command whose clashing alternative(s) can be removed inline.
    Replaceable(Vec<ConflictTarget>),
}

/// Whether two chords represent the same physical shortcut on `platform` (e.g. `Primary` equals
/// `Ctrl` on Windows/Linux and `Super` on macOS).
pub(super) fn chord_matches(a: Chord, b: Chord, platform: KeyPlatform) -> bool {
    if a.key() != b.key() {
        return false;
    }
    let mac = platform == KeyPlatform::Mac;
    let mods = |c: Chord| {
        let ctrl = c.has(ChordMod::Ctrl) || (!mac && c.has(ChordMod::Primary));
        let super_ = c.has(ChordMod::Super) || (mac && c.has(ChordMod::Primary));
        (ctrl, super_, c.has(ChordMod::Alt), c.has(ChordMod::Shift), c.has(ChordMod::Hyper))
    };
    mods(a) == mods(b)
}

/// Whether `sequence` starts with every recorded stroke in `strokes` on the current platform.
pub(super) fn sequence_starts_with(sequence: &[Chord], strokes: &[Chord]) -> bool {
    if strokes.is_empty() || sequence.len() < strokes.len() {
        return false;
    }
    let platform = KeyPlatform::current();
    strokes.iter().zip(sequence.iter()).all(|(&a, &b)| chord_matches(a, b, platform))
}

/// Whether `spec` parses to the same ordered key sequences as `default` on the current platform.
pub(super) fn is_default_spec(spec: &str, default: &KeyBindings) -> bool {
    KeyBindings::parse_alternatives(spec)
        .is_ok_and(|parsed| bindings_equal(&parsed, default, KeyPlatform::current()))
}

fn push_unique(out: &mut Vec<String>, title: String) {
    if !out.contains(&title) {
        out.push(title);
    }
}

fn is_prompt_bind(id: &str) -> bool {
    Bind::by_id(id).is_some_and(Bind::is_prompt)
}

/// Whether `seq` is registered as an unscoped (global) multi-stroke entry in `ChordMachine`.
/// Prompt bindings (`Bind::is_prompt`) carry `when_str("prompt")` and stay scope-aware.
fn is_global_chord(seq: &KeySequence, is_prompt: bool) -> bool {
    seq.len() >= 2 && !is_prompt
}

/// Single-stroke and `when`-scoped prompt multi-stroke conflicts remain scope-aware; unscoped
/// multi-stroke `ChordMachine` sequences intercept globally, so any clash involving one is
/// checked across all scopes.
fn sequences_conflict(
    candidate: &KeySequence,
    candidate_is_prompt: bool,
    existing: &KeySequence,
    existing_is_prompt: bool,
    same_scope: bool,
    platform: KeyPlatform,
) -> bool {
    (same_scope
        || is_global_chord(candidate, candidate_is_prompt)
        || is_global_chord(existing, existing_is_prompt))
        && candidate.clashes_with(existing, platform)
}

/// Hidden built-ins also handled inside picker and focused-pane contexts alongside their `Global`
/// scope (`features/switcher/src/project/mod.rs` handles `HomeFolder` and `Tab1..=Tab9` alongside
/// `OpenProject`; `features/panels/src/keys.rs` handles `Tab1..=Tab9` in focused panes).
fn hidden_overlaps_scope(bind: Bind, target: KeyScope) -> bool {
    scopes_overlap(target, bind.scope())
        || (bind == Bind::HomeFolder && target == KeyScope::Picker)
        || (Bind::TABS.contains(&bind)
            && matches!(target, KeyScope::Picker | KeyScope::Pane | KeyScope::Browser))
}

/// Bindings of an unlisted built-in that participate in shortcut conflict detection.
///
/// Find-step defaults belong to the visible browser commands. Their unlisted session aliases only
/// claim keys when the user explicitly overrides those aliases.
fn hidden_bindings(bind: Bind, overridden: Option<KeyBindings>) -> Option<KeyBindings> {
    match bind {
        Bind::FindNext | Bind::FindPrev => overridden,
        _ => Some(overridden.unwrap_or_else(|| keybind_bindings(bind.default_keybind()))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn find_step_defaults_do_not_claim_browser_shortcuts() {
        assert!(hidden_bindings(Bind::FindNext, None).is_none());
        assert!(hidden_bindings(Bind::FindPrev, None).is_none());

        let explicit = KeyBindings::parse_alternatives("ctrl+shift+g").unwrap();
        assert_eq!(hidden_bindings(Bind::FindPrev, Some(explicit.clone())), Some(explicit));
    }

    #[test]
    fn other_unlisted_bindings_keep_their_defaults() {
        let bindings = hidden_bindings(Bind::HomeFolder, None).unwrap();
        assert!(!bindings.sequences().is_empty());
    }
}

/// Checks `candidate` for command `id` against overlapping non-listed built-in rows, the 4 fixed
/// macOS menu bar items (on `KeyPlatform::Mac` when overlapping `Global`), and listed `entries`.
pub(super) fn check(entries: &[Entry], id: &str, candidate: &KeySequence) -> ConflictCheck {
    let platform = KeyPlatform::current();
    let target_scope = command_scope(id);
    let candidate_is_prompt = is_prompt_bind(id);
    let mut has_blocked = false;
    let mut all_titles = Vec::new();

    for b in all().iter().filter(|b| !b.listed && b.id != id) {
        let same_scope = hidden_overlaps_scope(b.bind, target_scope);
        let Some(kb) = hidden_bindings(b.bind, overrides::bindings(b.id)) else {
            continue;
        };
        if kb.sequences().iter().any(|seq| {
            sequences_conflict(candidate, candidate_is_prompt, seq, b.bind.is_prompt(), same_scope, platform)
        }) {
            has_blocked = true;
            push_unique(&mut all_titles, b.title());
        }
    }

    if platform == KeyPlatform::Mac
        && (is_global_chord(candidate, candidate_is_prompt)
            || scopes_overlap(target_scope, KeyScope::Global))
    {
        let reserved = [
            ("mod+shift+n", t!("desktop.menu.newWindow")),
            ("mod+shift+w", t!("desktop.menu.closeWindow")),
            ("mod+alt+shift+w", t!("rune.menu.file.closeAll")),
            ("ctrl+mod+f", t!("desktop.menu.toggleFullScreen")),
        ];
        for (spec, title) in reserved {
            if let Ok(kb) = KeyBindings::parse_alternatives(spec)
                && kb.sequences().iter().any(|seq| candidate.clashes_with(seq, platform))
            {
                has_blocked = true;
                push_unique(&mut all_titles, title.to_owned());
            }
        }
    }

    let mut replaceable = Vec::new();
    for entry in entries.iter().filter(|e| e.id != id) {
        let same_scope = scopes_overlap(target_scope, command_scope(&entry.id));
        let existing_is_prompt = is_prompt_bind(&entry.id);
        if !entry.bindings.sequences().iter().any(|seq| {
            sequences_conflict(candidate, candidate_is_prompt, seq, existing_is_prompt, same_scope, platform)
        }) {
            continue;
        }
        push_unique(&mut all_titles, entry.title.clone());
        let remaining: Vec<KeySequence> = entry
            .bindings
            .sequences()
            .iter()
            .filter(|seq| {
                !sequences_conflict(candidate, candidate_is_prompt, seq, existing_is_prompt, same_scope, platform)
            })
            .cloned()
            .collect();
        let replacement_spec = if remaining.is_empty() {
            "none".to_owned()
        } else {
            KeyBindings::from_sequences(remaining).to_string()
        };
        replaceable.push(ConflictTarget {
            id: entry.id.clone(),
            title: entry.title.clone(),
            replacement_spec,
        });
    }

    if has_blocked {
        ConflictCheck::Blocked(all_titles)
    } else if !replaceable.is_empty() {
        ConflictCheck::Replaceable(replaceable)
    } else {
        ConflictCheck::None
    }
}
