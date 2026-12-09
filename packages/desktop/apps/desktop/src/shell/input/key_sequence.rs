//! Key chords in progress (`shell/commands/command.tsx`, `keymap.ts`, `key-sequence.tsx`,
//! opencode#64395): a shortcut of several strokes (`"Ctrl+K Ctrl+C"`) holds the keys it has so
//! far via `rune::ChordMachine` (no-timeout mode), and a card at the window's foot lists the
//! reachable continuations from `rune::Keymap::pending_continuations_in`. Escape clears it,
//! Backspace pops its last stroke, and a key that doesn't continue it ends it and passes on.
//! Desktop reads these keys on the document before the focused element: here a focused field asks
//! first ([`field_key`], from `App::shortcut`) and the window's key handler asks before anything
//! else ([`window_key`]).

use opencode_kernel::OverlayKind;
use opencode_ui::keymap::sequence;
use opencode_ui::palette::{Elevate, Pal};
use rune::{
    BufferedKey, Chord, ChordEffect, ChordEvent, ChordKey, ChordMachine, ChordMod, El, Key,
    KeyContext, KeyEvent, Modifier, Mods, PendingScope, StrokeRef, TextStyle, Tx, col, row, text,
};

use crate::App;
use crate::keymap::{self, Bind};

/// What the focused field's handler did with the last key it showed the chords: nothing to
/// remember, or it passed that key on, so the window's handler doesn't step the sequence again.
#[derive(Default, PartialEq)]
enum Seen {
    #[default]
    Nothing,
    Passed(KeyEvent),
}

#[derive(Default)]
pub(crate) struct State {
    machine: ChordMachine,
    seen: Seen,
}

pub(crate) static SEQUENCE: opencode_kernel::Slot<State> = opencode_kernel::Slot::new();

/// `key-sequence.tsx`'s row text: 13px on the compact 16px line.
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

/// Desktop's stricter text-field guard (`typesCharacter` in `shell/commands/keymap.ts`): suppresses
/// `rune::types_character` strokes as well as bare/Shift-only editing & navigation keys while a
/// text field has focus, allowing only strokes with a shortcut modifier or `Tab` to start a chord.
fn suppress_in_text_field(chord: Chord) -> bool {
    let has_shortcut_mod = chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper);
    rune::types_character(chord) || (!has_shortcut_mod && chord.key() != ChordKey::Tab)
}

/// A key from a focused text field, before the field edits with it. A chord whose first key
/// types a character never starts here (`outsideText`).
pub(crate) fn field_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if resting(s) {
        return false;
    }
    let took = key(s, ev, true, tx);
    s.kernel.slots.get_mut(&SEQUENCE).seen = if took { Seen::Nothing } else { Seen::Passed(ev.clone()) };
    took
}

/// A key at the window's handler: nothing has focus, or what has passed the key on.
pub(crate) fn window_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if resting(s) {
        return false;
    }
    // The field that passed this key on already showed it to the sequence.
    if tx.focused().is_some() && s.kernel.slots.untracked(&SEQUENCE).seen == Seen::Passed(ev.clone()) {
        s.kernel.slots.get_mut(&SEQUENCE).seen = Seen::Nothing;
        return false;
    }
    key(s, ev, false, tx)
}

/// No chord is bound and none is in progress: keys cost nothing here.
fn resting(s: &App) -> bool {
    !s.kernel.slots.untracked(&SEQUENCE).machine.is_pending() && !keymap::overrides::has_chords()
}

fn key(s: &mut App, ev: &KeyEvent, editing: bool, tx: &mut Tx) -> bool {
    // A modifier going down is no stroke, and a fired command's stand-in key is none either.
    // Desktop's keymap takes the modifier's own keydown for a key that continues nothing, so there
    // Ctrl+K Ctrl+C runs only with Ctrl held from the first key to the last. That is a bug there
    // (opencode#65734, draft fix opencode#65735), not copied: letting the modifier go is fine here.
    if matches!(ev.key, Key::Modifier { .. }) {
        return false;
    }
    let bare = ev.mods == Mods::default();
    // `createAppKeymap`'s `blocked`: no shortcut runs while Settings records one or a dialog is open.
    let recording = s.settings_open()
        && s.kernel
            .slots
            .untracked(&crate::settings::SETTINGS_PAGES)
            .shortcuts
            .capture
            .recording()
            .is_some();
    let blocked = recording || s.kernel.overlays.has_kind(OverlayKind::Dialog);
    let mut machine = s.kernel.slots.untracked(&SEQUENCE).machine.clone();
    let mut run_id: Option<String> = None;
    let (took, effects) = if blocked {
        (false, machine.step(ChordEvent::Cancel))
    } else if matches!(ev.key, Key::Escape) && bare {
        if machine.is_pending() {
            (true, machine.step(ChordEvent::Cancel))
        } else {
            (false, Default::default())
        }
    } else if matches!(ev.key, Key::Backspace) && bare {
        if machine.is_pending() {
            (true, machine.step(ChordEvent::Pop { now: 0.0, timeout_secs: f64::INFINITY }))
        } else {
            (false, Default::default())
        }
    } else if let Some(chords) = keymap::overrides::chords_keymap() {
        let ctx = KeyContext::new();
        let mut strokes: Vec<StrokeRef<'_>> =
            machine.pending_keys().iter().map(BufferedKey::as_stroke).collect();
        strokes.push(StrokeRef::from_tx(ev, tx));
        let matched = chords.match_strokes_filtered(
            &strokes,
            &ctx,
            &[&ctx],
            |c| editing && suppress_in_text_field(c),
        );
        if let Some(id) = matched.exact.into_iter().flatten().next() {
            run_id = Some(id);
            (true, machine.step(ChordEvent::Completed))
        } else if matched.has_longer_prefix
            && let Some(chord) = matched.last_chord
        {
            let fx = machine.step(ChordEvent::Buffer {
                key: BufferedKey {
                    ev: ev.clone(),
                    physical_key: tx.physical_key(),
                    key_base: tx.key_base(),
                    key_modifier_state: tx.key_modifier_state(),
                    key_fallback: tx.key_fallback(),
                    chord,
                },
                has_exact_match: false,
                scope: PendingScope::default(),
                now: 0.0,
                timeout_secs: f64::INFINITY,
            });
            (true, fx)
        } else {
            (false, machine.step(ChordEvent::Mismatch { scope_matches: false }))
        }
    } else {
        (false, machine.step(ChordEvent::Cancel))
    };
    if effects.into_iter().any(|e| matches!(e, ChordEffect::PendingChanged)) {
        tx.instant();
        s.kernel.slots.get_mut(&SEQUENCE).machine = machine;
    }
    if let Some(id) = run_id {
        run(s, &id, tx);
    }
    took
}

/// Runs the command whose chord just finished. A table row's command lives in the key handler
/// that owns its shortcut, so the handlers run once more with that row fired: each
/// `Bind::matches` then answers for it alone, and the stand-in key (a modifier's release) is
/// nobody's shortcut. Any other command runs by its id, as the palette runs it.
fn run(s: &mut App, id: &str, tx: &mut Tx) {
    if Bind::by_id(id).is_none() {
        s.run_command(id, tx);
        return;
    }
    let stand_in = KeyEvent { key: Key::Modifier { modifier: Modifier::Fn, pressed: false }, mods: Mods::default() };
    sequence::with_fired(id, || super::keys::on_key(s, &stand_in, tx));
}

/// The command's title for the hint (`command.title(id)`), its id when it has none here.
fn title(s: &App, id: &str) -> String {
    if let Some(bind) = Bind::by_id(id) {
        return bind.binding().title();
    }
    s.catalog().into_iter().find(|c| c.id == id).map_or_else(|| id.to_owned(), |c| c.title.to_owned())
}

/// `KeySequenceHint`: the strokes so far as neutral keycaps, then a row per key that continues
/// them: its keycaps and the command it runs, or "…" when more keys follow. It takes no pointer.
pub(crate) fn view(s: &App, p: &Pal) -> Option<El> {
    let state = s.kernel.slots.get(&SEQUENCE);
    if !state.machine.is_pending() {
        return None;
    }
    let ghost = |chord: Chord| {
        opencode_ui::keycap::chord(p, keymap::caps(chord), opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Quiet)
    };
    let chords = keymap::overrides::chords_keymap();
    let ctx = KeyContext::new();
    let next = chords
        .as_deref()
        .map(|km| km.pending_continuations_in(&state.machine, &ctx, &[&ctx]))
        .unwrap_or_default();
    let mut keys = col().key("key-sequence-keys").gap(4.0);
    let mut names = col().key("key-sequence-names").gap(4.0).grow(1.0).shrink().min_w(0.0);
    for (n, cont) in next.into_iter().enumerate() {
        // A stroke that both runs a command and goes on shows as going on.
        let name = if cont.has_more {
            "…".to_owned()
        } else {
            cont.action.map_or_else(|| "…".to_owned(), |id| title(s, id))
        };
        keys = keys.child(row().key(format!("key-{n}")).h(18.0).center_y().child(ghost(cont.chord)));
        names = names.child(row().key(format!("name-{n}")).h(18.0).center_y().child(text(name).font(ROW).color(p.text).truncate()));
    }
    let held_caps: Vec<String> = state.machine.pending_chords().flat_map(keymap::caps).collect();
    let card = col()
        .key("key-sequence-hint")
        .role("status")
        .min_w(240.0)
        .padding(12.0)
        .gap(8.0)
        // `rounded-xl` is 10px in Desktop's theme (measured on the card: border-radius 10px).
        .radius(10.0)
        .fill(p.bg_base)
        .elevate(p.floating)
        .child(opencode_ui::keycap::chord(p, &held_caps, opencode_ui::keycap::Size::Md, opencode_ui::keycap::Tone::Selected))
        .child(row().gap(12.0).child(keys).child(names));
    Some(row().key("key-sequence").pin(Some(0.0), None, Some(0.0), Some(24.0)).justify_center().inert().raise().child(card))
}
