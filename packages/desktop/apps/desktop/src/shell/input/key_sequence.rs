//! Key chords in progress (`shell/commands/command.tsx`, `keymap.ts`, `key-sequence.tsx`,
//! opencode#64395) and the terminal leader key: a shortcut of several strokes (`"Ctrl+K Ctrl+C"`)
//! holds the keys it has so far via `rune::ChordMachine` (no-timeout mode), and a card at the
//! window's foot lists the reachable continuations from `rune::Keymap::pending_continuations_in`.
//! Escape clears it, Backspace pops its last stroke, and a key that doesn't continue it ends it
//! and passes on. Inside a focused terminal, an optional leader key arms a single-shot prefix
//! that dispatches OpenCode shortcuts (with bare-key shorthand and double-tap passthrough).
//! Desktop reads these keys on the document before the focused element: here a focused field asks
//! first ([`field_key`], from `App::shortcut`) and the window's key handler asks before anything
//! else ([`window_key`]).

use std::borrow::Cow;
use std::hash::{DefaultHasher, Hash, Hasher};

use opencode_i18n::t;
use opencode_kernel::OverlayKind;
use opencode_ui::keycap::{self, Size as KeycapSize, Tone as KeycapTone};
use opencode_ui::keymap::sequence;
use opencode_ui::palette::{Elevate, Pal};
use rune::{
    BufferedKey, Chord, ChordEffect, ChordEvent, ChordKey, ChordMachine, ChordMod, El, Key,
    KeyBinding, KeyContext, KeyEvent, KeyPlatform, Keymap, Modifier, Mods, PendingScope,
    StrokeMatch, StrokeRef, TextStyle, Tx, col,
    row, text,
};

use crate::App;
use crate::keymap::{self, Bind};
use crate::terminal::TerminalKeyIntercept;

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
    prompt_origin: Option<u64>,
    seen: Seen,
    leader_armed: bool,
    leader_stroke: Option<BufferedKey>,
    dispatching_leader: bool,
    leave_focus_key: Option<KeyEvent>,
}

pub(crate) static SEQUENCE: opencode_kernel::Slot<State> = opencode_kernel::Slot::new();

/// Whether `s`'s multi-stroke chord machine currently awaits a continuation stroke.
pub(crate) fn is_pending(s: &App) -> bool {
    s.kernel.slots.try_untracked(&SEQUENCE).is_some_and(|st| st.machine.is_pending())
}

/// Cancels any pending multi-stroke chord sequence in `s`, returning `true` if one was active.
pub(crate) fn cancel(s: &mut App, tx: &mut Tx) -> bool {
    if !is_pending(s) {
        return false;
    }
    let mut machine = s.kernel.slots.untracked(&SEQUENCE).machine.clone();
    let effects = machine.step(ChordEvent::Cancel);
    if effects.into_iter().any(|e| matches!(e, ChordEffect::PendingChanged)) {
        set_machine(s, machine);
        tx.instant();
        return true;
    }
    false
}

/// Disarms any armed terminal leader prefix and cancels any pending multi-stroke chord on window
/// blur, returning `true` if either visibly changed.
pub(crate) fn disarm_on_blur(s: &mut App, tx: &mut Tx) -> bool {
    disarm_leader(s, tx) | cancel(s, tx)
}

fn set_machine(s: &mut App, machine: ChordMachine) {
    let pending = machine.is_pending();
    let slot = s.kernel.slots.get_mut(&SEQUENCE);
    if !pending {
        slot.prompt_origin = None;
    }
    slot.machine = machine;
    #[cfg(not(target_arch = "wasm32"))]
    rune::Tracked::untracked(&s.workspace_panes.browser).host.set_sequence_pending(pending);
}

/// `key-sequence.tsx`'s row text: 13px on the compact 16px line.
const ROW: TextStyle = TextStyle::new(13.0, 440.0).lh(16.0).tracking(-0.04);

/// Desktop's stricter text-field guard (`typesCharacter` in `shell/commands/keymap.ts`): suppresses
/// `rune::types_character` strokes as well as bare/Shift-only editing & navigation keys while a
/// text field has focus, allowing only strokes with a shortcut modifier, `Tab`, or (inside the
/// composer prompt) any `valid_prompt_first_stroke` (including `Enter` and `F1`–`F24`).
fn suppress_in_text_field(chord: Chord, in_prompt: bool) -> bool {
    if in_prompt {
        return rune::types_character(chord)
            || (!keymap::valid_prompt_first_stroke(chord) && chord.key() != ChordKey::Tab);
    }
    let has_shortcut_mod = chord.has(ChordMod::Primary)
        || chord.has(ChordMod::Ctrl)
        || chord.has(ChordMod::Alt)
        || chord.has(ChordMod::Super)
        || chord.has(ChordMod::Hyper);
    rune::types_character(chord) || (!has_shortcut_mod && chord.key() != ChordKey::Tab)
}

fn prompt_focused(s: &App, tx: &Tx) -> bool {
    tx.focused() == Some("prompt") && rune::Tracked::untracked(&s.composer).focused
}

/// Untracked identity stamp of the active composer target (`Route`, checked-out server, and
/// queued-message edit id when editing a queued prompt), or `None` when no composer route is open.
fn prompt_target_stamp(s: &App) -> Option<u64> {
    let checkout = s.checkout.active_untracked();
    let mut h = DefaultHasher::new();
    match rune::Tracked::untracked(&s.route) {
        crate::Route::Session { server, id } => {
            let editing = s
                .kernel
                .slots
                .untracked(&crate::queue::QUEUE_OPS)
                .for_server(checkout)
                .get(id.as_str())
                .and_then(|q| q.editing());
            (1u8, checkout.as_str(), server.as_str(), id.as_str(), editing).hash(&mut h);
        }
        crate::Route::Draft(id) => {
            (2u8, checkout.as_str(), id.as_str()).hash(&mut h);
        }
        crate::Route::Home | crate::Route::Automations => return None,
    }
    Some(h.finish())
}

/// Whether a dialog, shortcut capture, request dock, or blocking overlay/menu covers the prompt
/// (excluding the composer suggestion popover so multi-stroke submit chords can still accept it).
fn prompt_blocked(s: &App) -> bool {
    is_blocked(s)
        || rune::Tracked::untracked(&s.composer).is_composing()
        || s.dock_shown()
        || s.diag.knobs.open
        || s.kernel.overlays.entries().iter().any(|e| {
            matches!(
                e.kind,
                OverlayKind::Dialog | OverlayKind::Sheet | OverlayKind::Menu | OverlayKind::Popover
            )
        })
        || rune::Tracked::untracked(&s.popup).is_open()
        || rune::Tracked::untracked(&s.plugins).overlay.is_open()
        || s.kernel.slots.untracked(&crate::add_menu::ADD_MENU).open()
        || s.composer_ext.pickers.open().is_some()
        || (s.narrow() && {
            let narrow = &rune::Tracked::untracked(&s.layout).narrow;
            narrow.tabs.is_open() || narrow.more.is_open()
        })
}

fn active_context(s: &App, in_prompt: bool) -> KeyContext {
    let mut ctx = KeyContext::new();
    if in_prompt && !prompt_blocked(s) {
        ctx.insert_tag("prompt");
    }
    ctx
}

fn cancel_if_scope_left(s: &mut App, in_prompt: bool, tx: &mut Tx) -> bool {
    let (pending, origin) = {
        let st = s.kernel.slots.untracked(&SEQUENCE);
        (st.machine.is_pending(), st.prompt_origin)
    };
    if !pending {
        return false;
    }
    let prompt_left = origin.is_some_and(|want| {
        !in_prompt || prompt_blocked(s) || prompt_target_stamp(s) != Some(want)
    });
    if !is_blocked(s) && !prompt_left {
        return false;
    }
    let changed = cancel(s, tx);
    if !changed && s.kernel.slots.untracked(&SEQUENCE).prompt_origin.is_some() {
        s.kernel.slots.get_mut(&SEQUENCE).prompt_origin = None;
    }
    changed
}

/// Cancels a pending chord when a dialog/capture blocks input or when a prompt-scoped chord leaves
/// its focus, target tab/route, or is covered by a dock/overlay. Scheduled in `stage::REACT_STATUS`
/// so cancellation stays deterministic without view writes.
pub(crate) fn poll_focus_scope(s: &mut App, _now: f64, tx: &mut Tx) -> bool {
    if !s.kernel.slots.untracked(&SEQUENCE).machine.is_pending() {
        return false;
    }
    cancel_if_scope_left(s, prompt_focused(s, tx), tx)
}

/// `createAppKeymap`'s `blocked`: no shortcut or leader prefix runs while Settings records one or
/// a dialog is open.
fn is_blocked(s: &App) -> bool {
    s.settings_is_capturing() || s.kernel.overlays.has_kind(OverlayKind::Dialog)
}

/// Disarms any pending terminal leader prefix and clears stale leave-focus state. Returns `true`
/// when the leader prefix was visibly armed (and schedules an instant frame).
pub(crate) fn disarm_leader(s: &mut App, tx: &mut Tx) -> bool {
    let (armed, has_aux) = {
        let st = s.kernel.slots.untracked(&SEQUENCE);
        (st.leader_armed, st.leader_stroke.is_some() || st.leave_focus_key.is_some())
    };
    if !armed && !has_aux {
        return false;
    }
    let slot = s.kernel.slots.get_mut(&SEQUENCE);
    slot.leader_armed = false;
    slot.leader_stroke = None;
    slot.leave_focus_key = None;
    if armed {
        tx.instant();
    }
    armed
}

/// A key from a focused text field, before the field edits with it. A chord whose first key
/// types a character never starts here (`outsideText`).
pub(crate) fn field_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    disarm_leader(s, tx);
    if resting(s) {
        return false;
    }
    let in_prompt = prompt_focused(s, tx);
    cancel_if_scope_left(s, in_prompt, tx);
    if resting(s) {
        return false;
    }
    let took = key(s, ev, true, in_prompt, tx);
    s.kernel.slots.get_mut(&SEQUENCE).seen = if took { Seen::Nothing } else { Seen::Passed(ev.clone()) };
    took
}

/// A key at the window's handler: nothing has focus, or what has passed the key on.
pub(crate) fn window_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let disarm = {
        let st = s.kernel.slots.untracked(&SEQUENCE);
        st.leader_armed && (tx.focused() != Some(crate::terminal::grid::SCREEN_KEY) || is_blocked(s))
    };
    if disarm {
        disarm_leader(s, tx);
    }
    if s.kernel.slots.untracked(&SEQUENCE).leave_focus_key.as_ref().is_some_and(|k| k != ev) {
        s.kernel.slots.get_mut(&SEQUENCE).leave_focus_key = None;
    }
    if resting(s) {
        return false;
    }
    // The field that passed this key on already showed it to the sequence.
    if tx.focused().is_some() && matches!(&s.kernel.slots.untracked(&SEQUENCE).seen, Seen::Passed(passed) if passed == ev) {
        s.kernel.slots.get_mut(&SEQUENCE).seen = Seen::Nothing;
        return false;
    }
    cancel_if_scope_left(s, prompt_focused(s, tx), tx);
    if resting(s) {
        return false;
    }
    key(s, ev, false, false, tx)
}

/// Terminal-focused key interception for the optional terminal leader key and multi-stroke chords.
pub(crate) fn terminal_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> TerminalKeyIntercept {
    let (dispatching, leave_matches, has_stale_leave, armed) = {
        let st = s.kernel.slots.untracked(&SEQUENCE);
        let leave_matches = st.leave_focus_key.as_ref() == Some(ev);
        (st.dispatching_leader, leave_matches, st.leave_focus_key.is_some() && !leave_matches, st.leader_armed)
    };
    if dispatching {
        return TerminalKeyIntercept::SkipTerminal;
    }
    if leave_matches {
        s.kernel.slots.get_mut(&SEQUENCE).leave_focus_key = None;
        return TerminalKeyIntercept::SkipTerminal;
    }
    if has_stale_leave {
        s.kernel.slots.get_mut(&SEQUENCE).leave_focus_key = None;
    }
    if matches!(ev.key, Key::Modifier { .. }) {
        return TerminalKeyIntercept::Pass;
    }
    if is_blocked(s) {
        disarm_leader(s, tx);
        if s.kernel.slots.untracked(&SEQUENCE).machine.is_pending() {
            key(s, ev, false, false, tx);
        }
        return TerminalKeyIntercept::Pass;
    }

    let leader_key = s.settings.terminal_leader_key();

    // Case A: leader prefix is armed.
    if armed {
        let Some(leader) = leader_key else {
            disarm_leader(s, tx);
            return TerminalKeyIntercept::Pass;
        };
        if super::keys::is_bare_escape(ev, tx) {
            disarm_leader(s, tx);
            return TerminalKeyIntercept::Consumed;
        }
        if leader.matches_tx(ev, tx) {
            if tx.key_repeat() {
                return TerminalKeyIntercept::Consumed;
            }
            disarm_leader(s, tx);
            return TerminalKeyIntercept::SendToTerminal;
        }
        let leader_stroke = {
            let slot = s.kernel.slots.get_mut(&SEQUENCE);
            slot.leader_armed = false;
            slot.leader_stroke.take()
        };
        tx.instant();

        // 1. Check whether [leader_key, ev] completes or continues a multi-stroke chord.
        if let Some(leader_buf) = leader_stroke
            && try_leader_multi_stroke(s, leader_buf, ev, tx)
        {
            return TerminalKeyIntercept::Consumed;
        }

        // 2. F6 / Shift+F6 leaves terminal focus via Rune's landmark cycle.
        if ev.key == Key::Function(6) && !ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd {
            s.kernel.slots.get_mut(&SEQUENCE).leave_focus_key = Some(ev.clone());
            return TerminalKeyIntercept::SkipTerminal;
        }

        // 3. Dispatch terminal-chrome and app shortcuts (plus bare-key shorthands).
        dispatch_from_leader(s, ev, tx);
        return TerminalKeyIntercept::Consumed;
    }

    // Case B: leader prefix is not armed.
    if let Some(leader) = leader_key
        && !tx.key_repeat()
        && !super::keys::is_bare_escape(ev, tx)
        && leader.matches_tx(ev, tx)
    {
        let stroke = buffered(ev, tx, leader);
        let slot = s.kernel.slots.get_mut(&SEQUENCE);
        slot.leader_armed = true;
        slot.leader_stroke = Some(stroke);
        tx.instant();
        return TerminalKeyIntercept::Consumed;
    }

    // Multi-stroke chords bound in Settings › Shortcuts also work inside the terminal without
    // hijacking unmodified typing. When a terminal leader key is set, skip starting new chords
    // here so unarmed Ctrl/Alt shortcuts pass straight to the PTY (while still finishing any
    // pending chord).
    if (leader_key.is_none() || s.kernel.slots.untracked(&SEQUENCE).machine.is_pending())
        && terminal_chord_key(s, ev, tx)
    {
        return TerminalKeyIntercept::Consumed;
    }

    // Let bare Escape bubble up to `keys::on_key` when a permission prompt is visibly waiting
    // (with no overlay, shortcut capture, armed leader, or pending chord ahead of it) so it
    // dismisses the permission instead of forwarding `\x1b` to the PTY.
    if super::keys::is_bare_escape(ev, tx)
        && !is_pending(s)
        && !s.settings_is_capturing()
        && !super::keys::covers_input(s)
        && crate::escape::permission_waiting(s)
    {
        return TerminalKeyIntercept::SkipTerminal;
    }

    TerminalKeyIntercept::Pass
}

/// `ev` as the chord machine buffers it: the stroke's platform details from `tx`, matched as `chord`.
fn buffered(ev: &KeyEvent, tx: &Tx, chord: Chord) -> BufferedKey {
    BufferedKey {
        ev: ev.clone(),
        physical_key: tx.physical_key(),
        key_base: tx.key_base(),
        key_modifier_state: tx.key_modifier_state(),
        key_fallback: tx.key_fallback(),
        chord,
    }
}

/// Buffers `key` with no timeout: a pending chord waits until a key ends it.
fn buffer(key: BufferedKey) -> ChordEvent {
    let scope = PendingScope::default();
    ChordEvent::Buffer { key, has_exact_match: false, scope, now: 0.0, timeout_secs: f64::INFINITY }
}

fn active_chords<'a>(s: &App, chords: &'a Keymap) -> Cow<'a, Keymap> {
    let has_stale = chords
        .bindings()
        .iter()
        .filter_map(KeyBinding::action)
        .any(|id| s.is_hidden_no_default_command(id));
    if !has_stale {
        return Cow::Borrowed(chords);
    }
    let mut active = Keymap::new();
    for binding in chords.bindings() {
        if binding.action().is_none_or(|id| !s.is_hidden_no_default_command(id)) {
            active.push(binding.clone());
        }
    }
    Cow::Owned(active)
}

fn match_active_chords(
    s: &App,
    chords: &Keymap,
    strokes: &[StrokeRef<'_>],
    ctx: &KeyContext,
    suppress_first: impl Fn(Chord) -> bool,
) -> StrokeMatch {
    let matched = chords.match_strokes_filtered(strokes, ctx, &[ctx], &suppress_first);
    if matched.exact.is_empty() && !matched.has_longer_prefix {
        return matched;
    }
    match active_chords(s, chords) {
        Cow::Borrowed(_) => matched,
        Cow::Owned(active) => active.match_strokes_filtered(strokes, ctx, &[ctx], suppress_first),
    }
}

fn try_leader_multi_stroke(s: &mut App, leader_buf: BufferedKey, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(chords) = keymap::overrides::chords_keymap() else {
        return false;
    };
    let ctx = KeyContext::new();
    let strokes = [leader_buf.as_stroke(), StrokeRef::from_tx(ev, tx)];
    let matched = match_active_chords(s, &chords, &strokes, &ctx, |_| false);
    if let Some(id) = matched.exact.into_iter().flatten().next() {
        let chord = exact_matched_chord(&id, &strokes, tx.key_platform()).or(matched.last_chord);
        run(s, &id, chord, tx);
        return true;
    }
    if matched.has_longer_prefix
        && let Some(chord) = matched.last_chord
    {
        let mut machine = s.kernel.slots.untracked(&SEQUENCE).machine.clone();
        drop(machine.step(ChordEvent::Cancel));
        drop(machine.step(buffer(leader_buf)));
        drop(machine.step(buffer(buffered(ev, tx, chord))));
        s.kernel.slots.get_mut(&SEQUENCE).prompt_origin = None;
        set_machine(s, machine);
        tx.instant();
        return true;
    }
    false
}

fn terminal_chord_key(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    cancel_if_scope_left(s, false, tx);
    let pending = s.kernel.slots.untracked(&SEQUENCE).machine.is_pending();
    if !pending && !keymap::overrides::has_chords() {
        return false;
    }
    if !pending {
        let m = ev.mods;
        let has_shortcut_mod = m.cmd || m.ctrl || m.alt || m.logo || tx.key_modifier_state().hyper();
        if !has_shortcut_mod {
            return false;
        }
    }
    let took = key(s, ev, false, false, tx);
    s.kernel.slots.get_mut(&SEQUENCE).seen = if took { Seen::Nothing } else { Seen::Passed(ev.clone()) };
    took
}

fn dispatch_from_leader(s: &mut App, ev: &KeyEvent, tx: &mut Tx) {
    s.kernel.slots.get_mut(&SEQUENCE).dispatching_leader = true;
    if !dispatch_leader_candidate(s, ev, tx) {
        dispatch_leader_shorthand(s, ev, tx);
    }
    s.kernel.slots.get_mut(&SEQUENCE).dispatching_leader = false;
}

fn dispatch_leader_candidate(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    crate::terminal::split::dispatch_leader_chrome(s, ev, tx)
        || super::keys::on_key_from_leader(s, ev, tx)
}

fn dispatch_leader_shorthand(s: &mut App, ev: &KeyEvent, tx: &mut Tx) -> bool {
    let m = ev.mods;
    if m.ctrl || m.cmd || m.alt || m.logo || tx.key_modifier_state().hyper() {
        return false;
    }
    let mac = KeyPlatform::current() == KeyPlatform::Mac;
    if let Some(ev_primary) = synthesize_shorthand(ev, tx, true, mac)
        && dispatch_leader_candidate(s, &ev_primary, tx)
    {
        return true;
    }
    if mac
        && let Some(ev_ctrl) = synthesize_shorthand(ev, tx, false, true)
        && dispatch_leader_candidate(s, &ev_ctrl, tx)
    {
        return true;
    }
    false
}

fn synthesize_shorthand(ev: &KeyEvent, tx: &Tx, primary: bool, mac: bool) -> Option<KeyEvent> {
    let shift = ev.mods.shift;
    let mods = match (primary, mac) {
        (true, true) => Mods { shift, cmd: true, logo: true, alt: false, ctrl: false },
        (true, false) => Mods { shift, cmd: true, ctrl: true, alt: false, logo: false },
        (false, _) => Mods { shift, ctrl: true, cmd: false, alt: false, logo: false },
    };
    let key = match &ev.key {
        Key::Text(t) => {
            let mut chars = t.chars();
            let c = chars.next().filter(|_| chars.next().is_none())?;
            if c == ' ' {
                Key::Text(" ".into())
            } else {
                let base = if ev.mods.shift && c.is_ascii_punctuation() {
                    c
                } else {
                    tx.key_base()
                        .filter(|b| b.is_ascii() && !b.is_whitespace())
                        .unwrap_or(c)
                        .to_ascii_lowercase()
                };
                if primary { Key::Command(base) } else { Key::Text(base.to_string()) }
            }
        }
        Key::Up | Key::Down | Key::Left | Key::Right | Key::Home | Key::End | Key::PageUp | Key::PageDown
        | Key::Tab | Key::Enter | Key::Backspace | Key::Delete | Key::Insert | Key::Function(_) => ev.key.clone(),
        _ => return None,
    };
    Some(KeyEvent { key, mods })
}

/// No chord is bound and none is in progress: keys cost nothing here.
fn resting(s: &App) -> bool {
    !s.kernel.slots.untracked(&SEQUENCE).machine.is_pending() && !keymap::overrides::has_chords()
}

fn key(s: &mut App, ev: &KeyEvent, editing: bool, in_prompt: bool, tx: &mut Tx) -> bool {
    // A modifier going down is no stroke, and a fired command's stand-in key is none either.
    // Desktop's keymap takes the modifier's own keydown for a key that continues nothing, so there
    // Ctrl+K Ctrl+C runs only with Ctrl held from the first key to the last. That is a bug there
    // (opencode#65734, draft fix opencode#65735), not copied: letting the modifier go is fine here.
    if matches!(ev.key, Key::Modifier { .. }) {
        return false;
    }
    if !s.kernel.slots.untracked(&SEQUENCE).machine.is_pending()
        && crate::keys::yields_to_layout_text(ev, tx)
    {
        return false;
    }
    let ext = tx.key_modifier_state();
    let bare = ev.mods == Mods::default() && !ext.hyper() && !ext.xkb_meta();
    let blocked = is_blocked(s);
    let mut machine = s.kernel.slots.untracked(&SEQUENCE).machine.clone();
    let mut run_id: Option<(String, Option<Chord>)> = None;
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
        let ctx = active_context(s, in_prompt);
        let prompt_ctx = ctx.has_tag("prompt");
        let pending = machine.pending_keys();
        let mut strokes: Vec<StrokeRef<'_>> = Vec::with_capacity(pending.len() + 1);
        strokes.extend(pending.iter().map(BufferedKey::as_stroke));
        strokes.push(StrokeRef::from_tx(ev, tx));
        let matched = match_active_chords(
            s,
            &chords,
            &strokes,
            &ctx,
            |c| editing && suppress_in_text_field(c, prompt_ctx),
        );
        if let Some(id) = matched.exact.into_iter().flatten().next() {
            let chord = exact_matched_chord(&id, &strokes, tx.key_platform()).or(matched.last_chord);
            run_id = Some((id, chord));
            (true, machine.step(ChordEvent::Completed))
        } else if matched.has_longer_prefix
            && let Some(chord) = matched.last_chord
        {
            (true, machine.step(buffer(buffered(ev, tx, chord))))
        } else {
            (false, machine.step(ChordEvent::Mismatch { scope_matches: false }))
        }
    } else {
        (false, machine.step(ChordEvent::Cancel))
    };
    if effects.into_iter().any(|e| matches!(e, ChordEffect::PendingChanged)) {
        tx.instant();
        let pending = machine.is_pending();
        let current_origin = (pending && in_prompt && !prompt_blocked(s))
            .then(|| prompt_target_stamp(s))
            .flatten();
        if pending {
            let slot = s.kernel.slots.get_mut(&SEQUENCE);
            slot.prompt_origin = slot.prompt_origin.or(current_origin);
        }
        set_machine(s, machine);
    }
    if let Some((id, chord)) = run_id {
        run(s, &id, chord, tx);
    }
    took
}

/// Returns the final `Chord` of the exact binding for `id` whose strokes match `strokes`
/// (avoiding `StrokeMatch::last_chord`, which Rune may pick from a longer matching prefix).
fn exact_matched_chord(id: &str, strokes: &[StrokeRef<'_>], platform: KeyPlatform) -> Option<Chord> {
    let kb = keymap::overrides::bindings(id)?;
    kb.sequences().iter().rev().find_map(|seq| {
        let chords = seq.chords();
        (chords.len() == strokes.len()
            && strokes.iter().zip(chords.iter()).all(|(s, c)| s.matches(c, platform)))
        .then(|| chords[chords.len() - 1])
    })
}

/// Runs the command whose chord just finished. A table row's command lives in the key handler
/// that owns its shortcut, so the handlers run once more with that row fired: each
/// `Bind::matches` then answers for it alone, and the stand-in key (a modifier's release) is
/// nobody's shortcut. Any other command runs by its id, as the palette runs it.
fn run(s: &mut App, id: &str, chord: Option<Chord>, tx: &mut Tx) {
    let Some(bind) = Bind::by_id(id) else {
        if !s.is_hidden_no_default_command(id) {
            s.run_command(id, tx);
        }
        return;
    };
    let stand_in = KeyEvent { key: Key::Modifier { modifier: Modifier::Fn, pressed: false }, mods: Mods::default() };
    if bind.is_prompt() {
        if !prompt_blocked(s) {
            sequence::with_fired_chord(id, chord, || {
                if bind == Bind::Newline || !s.suggest_key(&stand_in, tx) {
                    s.dispatch_prompt_bind(bind, tx);
                }
            });
        }
        return;
    }
    sequence::with_fired_chord(id, chord, || super::keys::on_key(s, &stand_in, tx));
}

/// The command's title for the hint (`command.title(id)`), its id when it has none here.
fn title(s: &App, id: &str) -> String {
    if let Some(bind) = Bind::by_id(id) {
        return bind.binding().title();
    }
    s.catalog().into_iter().find(|c| c.id == id).map_or_else(|| id.to_owned(), |c| c.title.to_owned())
}

/// `KeySequenceHint`: the strokes so far as neutral keycaps, then a row per key that continues
/// them: its keycaps and the command it runs, or "…" when more keys follow. While the terminal
/// leader key is armed, shows the leader keycaps with quick action hints. It takes no pointer.
pub(crate) fn view(s: &App, p: &Pal) -> Option<El> {
    let state = s.kernel.slots.get(&SEQUENCE);
    if state.machine.is_pending() {
        return Some(pending_chord_view(s, p, &state.machine, state.prompt_origin));
    }
    if state.leader_armed {
        return leader_view(s, p);
    }
    None
}

fn pending_chord_view(s: &App, p: &Pal, machine: &ChordMachine, prompt_origin: Option<u64>) -> El {
    let chords = keymap::overrides::chords_keymap();
    let filtered = chords.as_deref().map(|km| active_chords(s, km));
    let in_prompt = prompt_origin.is_some() && prompt_target_stamp(s) == prompt_origin;
    let ctx = active_context(s, in_prompt);
    let next = filtered
        .as_deref()
        .map(|km| km.pending_continuations_in(machine, &ctx, &[&ctx]))
        .unwrap_or_default();
    let rows = next.into_iter().map(|cont| {
        // A stroke that both runs a command and goes on shows as going on.
        let name = if cont.has_more {
            "…".to_owned()
        } else {
            cont.action.map_or_else(|| "…".to_owned(), |id| title(s, id))
        };
        (keycap::chord(p, keymap::caps(cont.chord), KeycapSize::Md, KeycapTone::Quiet), name)
    });
    let held_caps: Vec<String> = machine.pending_chords().flat_map(keymap::caps).collect();
    let held = keycap::chord(p, &held_caps, KeycapSize::Md, KeycapTone::Selected);
    hint_card(p, held, hint_rows(p, rows))
}

fn leader_view(s: &App, p: &Pal) -> Option<El> {
    let leader = s.settings.terminal_leader_key()?;
    if is_blocked(s) || s.terminal_focus().is_none() {
        return None;
    }
    let leader_caps = keymap::caps(leader);
    // Two fixed rows plus up to four live shortcuts: one allocation, no regrowth on `extend`.
    let mut hints: Vec<(Vec<String>, String)> = Vec::with_capacity(6);
    hints.push((leader_caps.clone(), t!("rune.keySequence.sendToTerminal").to_owned()));
    hints.push((keymap::caps(Chord::new(ChordKey::Escape)), t!("rune.keySequence.cancel").to_owned()));
    let live: [(Vec<String>, String); 4] = [
        (Bind::Palette.keycaps(), Bind::Palette.binding().title()),
        (keymap::TERMINAL_TOGGLE.keycaps(), t!("desktop.menu.toggleTerminal").to_owned()),
        (Bind::TabClose.keycaps(), Bind::TabClose.binding().title()),
        (
            if s.shows_sidebar() { Bind::Sidebar.keycaps() } else { Vec::new() },
            Bind::Sidebar.binding().title(),
        ),
    ];
    hints.extend(live.into_iter().filter(|(caps, _)| !caps.is_empty()));
    let rows = hints
        .into_iter()
        .map(|(caps, name)| (keycap::chord(p, &caps, KeycapSize::Md, KeycapTone::Quiet), name));
    let header = row()
        .gap(8.0)
        .center_y()
        .child(keycap::chord(p, &leader_caps, KeycapSize::Md, KeycapTone::Selected))
        .child(text(t!("rune.keySequence.leader")).font(ROW).color(p.muted));
    Some(hint_card(p, header, hint_rows(p, rows)))
}

/// The hint's keycap and name columns: a row per `(keycaps, name)`.
fn hint_rows(p: &Pal, rows: impl Iterator<Item = (El, String)>) -> El {
    let mut keys = col().key("key-sequence-keys").gap(4.0);
    let mut names = col().key("key-sequence-names").gap(4.0).grow(1.0).shrink().min_w(0.0);
    for (n, (caps, name)) in rows.enumerate() {
        keys = keys.child(row().key(format!("key-{n}")).h(18.0).center_y().child(caps));
        let name = text(name).font(ROW).color(p.text).truncate();
        names = names.child(row().key(format!("name-{n}")).h(18.0).center_y().child(name));
    }
    row().gap(12.0).child(keys).child(names)
}

/// `KeySequenceHint`'s card, `header` over `rows`, centred at the window's foot.
fn hint_card(p: &Pal, header: El, rows: El) -> El {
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
        .child(header)
        .child(rows);
    row().key("key-sequence").pin(Some(0.0), None, Some(0.0), Some(24.0)).justify_center().inert().raise().child(card)
}
