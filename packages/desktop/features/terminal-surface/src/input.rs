//! Keyboard and IME translation from Rune events into `terminal::KeyInput`, copy/paste, and scroll.

use opencode_ui::keymap::{Bind, overrides, takes_from_pane};
use rune::{Ime, Key, KeyEvent, KeyPlatform, Mods, PhysicalKeyCode, Tx};
use terminal::{GhosttyKey, GhosttyKey as G, KeyAction, KeyInput, ScrollOp, SelectionOp, StreamHandle};

use crate::{TabSession, TerminalSurfaceHost, TerminalTab, dir_name};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyOutcome {
    Ignored,
    Consumed,
    ConsumedResetBlink,
    /// Dispatched with the mobile touch-bar `Ctrl` latch applied; caller consumes `OneShot` and resets blink.
    ConsumedCtrlLatch,
    /// Open the terminal's find bar.
    OpenFind,
    /// Read the system clipboard and paste into the active terminal.
    Paste,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ImeOutcome {
    Ignored,
    Consumed,
    /// Committed soft-keyboard character dispatched with the mobile touch-bar `Ctrl` latch applied.
    ConsumedCtrlLatch,
    /// Committed multi-line text or control sequence to route through the paste guard.
    Paste(String),
}

/// How terminal key dispatch treats app/chrome shortcuts relative to the PTY.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DispatchMode {
    /// No terminal leader key configured (default behavior).
    Standard,
    /// Terminal leader key is active: keep pure terminal/clipboard shortcuts, while letting
    /// app/chrome Ctrl/Alt (and Kitty-protocol Cmd) shortcuts reach the PTY directly.
    LeaderActive,
    /// Double-tap `<leader>` `<leader>`: bypass app, chrome, and clipboard interception so the
    /// leader keystroke itself reaches the PTY directly.
    ForceTerminal,
}

/// Kitty keyboard protocol `report_event_types` flag (`1 << 1`: 2 = repeat, 3 = release).
pub(crate) const KITTY_REPORT_EVENTS: u8 = 1 << 1;
/// Sentinel for `unshifted_codepoint == None` (never a valid Unicode scalar).
const NO_UNSHIFTED: u32 = u32::MAX;
const MAX_HELD_KEYS: usize = 16;

const MOD_STRIP_CTRL: u8 = 1 << 0;
const MOD_STRIP_ALT: u8 = 1 << 1;
const MOD_FORCE_CTRL: u8 = 1 << 2;
const MOD_STRIP_SHIFT: u8 = 1 << 3;
const MOD_STRIP_CMD: u8 = 1 << 4;
const MOD_FORCE_SHIFT: u8 = 1 << 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct HeldKey {
    physical: Option<PhysicalKeyCode>,
    key: GhosttyKey,
    unshifted: u32,
    mod_flags: u8,
}

impl HeldKey {
    #[inline]
    const fn new(physical: Option<PhysicalKeyCode>, key: GhosttyKey, unshifted: Option<u32>, mod_flags: u8) -> Self {
        let unshifted = match unshifted { Some(cp) => cp, None => NO_UNSHIFTED };
        Self { physical, key, unshifted, mod_flags }
    }

    #[inline]
    const fn has(self, flag: u8) -> bool { (self.mod_flags & flag) != 0 }

    #[inline]
    const fn unshifted_codepoint(self) -> Option<u32> {
        if self.unshifted == NO_UNSHIFTED { None } else { Some(self.unshifted) }
    }
}

impl Default for HeldKey {
    fn default() -> Self { Self::new(None, GhosttyKey::Unidentified, None, 0) }
}

/// Zero-heap inline FIFO buffer of owned keys held while Kitty `report_event_types` is active.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct HeldKeys {
    entries: [HeldKey; MAX_HELD_KEYS],
    len: u8,
}

impl Default for HeldKeys {
    fn default() -> Self { Self { entries: [HeldKey::default(); MAX_HELD_KEYS], len: 0 } }
}

impl HeldKeys {
    #[inline]
    pub(crate) const fn is_empty(&self) -> bool { self.len == 0 }

    #[inline]
    pub(crate) fn clear(&mut self) { self.len = 0; }

    #[inline]
    fn has_unkeyed(&self) -> bool {
        self.entries[..usize::from(self.len)].iter().any(|e| e.physical.is_none())
    }

    fn upsert(&mut self, entry: HeldKey) {
        let len = usize::from(self.len);
        if let Some(slot) = self.entries[..len].iter_mut().find(|e| match (e.physical, entry.physical) {
            (Some(a), Some(b)) => a == b,
            _ => e.key == entry.key && e.unshifted == entry.unshifted && e.mod_flags == entry.mod_flags,
        }) {
            *slot = entry;
            return;
        }
        if len == MAX_HELD_KEYS {
            self.entries.copy_within(1..MAX_HELD_KEYS, 0);
            self.entries[MAX_HELD_KEYS - 1] = entry;
        } else {
            self.entries[len] = entry;
            self.len += 1;
        }
    }

    fn take_physical(&mut self, physical: PhysicalKeyCode) -> Option<HeldKey> {
        let idx = self.entries[..usize::from(self.len)].iter().position(|e| e.physical == Some(physical))?;
        Some(self.remove(idx))
    }

    fn take_logical(&mut self, physical: Option<PhysicalKeyCode>, key: GhosttyKey, unshifted: Option<u32>) -> Option<HeldKey> {
        let unshifted = unshifted.unwrap_or(NO_UNSHIFTED);
        let idx = self.entries[..usize::from(self.len)].iter().position(|e| {
            (physical.is_none() || e.physical.is_none())
                && e.key == key
                && (unshifted == NO_UNSHIFTED || e.unshifted == NO_UNSHIFTED || e.unshifted == unshifted)
        })?;
        Some(self.remove(idx))
    }

    fn remove(&mut self, idx: usize) -> HeldKey {
        let len = usize::from(self.len);
        let entry = self.entries[idx];
        self.entries.copy_within(idx + 1..len, idx);
        self.len -= 1;
        entry
    }
}

/// Per-event host options for [`dispatch_key`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DispatchCtx {
    pub viewport_rows: u16,
    pub option_meta: bool,
    pub plugin_takes_chord: bool,
    pub mode: DispatchMode,
    pub ctrl_latched: bool,
}

/// Whether `mods` holds the primary shortcut modifier for `platform`: `⌘` on macOS
/// (excluding `Ctrl`, since `Mods::cmd` is `logo || ctrl` on `wasm32`), else `Ctrl`.
pub(crate) fn primary_mod(mods: Mods, platform: KeyPlatform) -> bool {
    if platform == KeyPlatform::Mac { mods.cmd && !mods.ctrl } else { mods.ctrl }
}

/// Whether `mods` holds the logo key on `platform` (`⌘` on macOS, `Win`/`Super` elsewhere),
/// excluding `Ctrl`-only events on `wasm32` where `Mods::cmd` is `logo || ctrl`.
pub(crate) fn logo_held_on(mods: Mods, platform: KeyPlatform) -> bool {
    mods.logo || (platform == KeyPlatform::Mac && mods.cmd && !mods.ctrl)
}

fn ctrl_held_on(mods: Mods, platform: KeyPlatform) -> bool {
    mods.ctrl || (platform != KeyPlatform::Mac && mods.cmd && !mods.logo)
}

fn strip_dropped_mods(mods: Mods, platform: KeyPlatform) -> u8 {
    let mut flags = 0;
    if ctrl_held_on(mods, platform) { flags |= MOD_STRIP_CTRL; }
    if mods.alt { flags |= MOD_STRIP_ALT; }
    if mods.shift { flags |= MOD_STRIP_SHIFT; }
    if logo_held_on(mods, platform) { flags |= MOD_STRIP_CMD; }
    flags
}

pub fn dispatch_key(
    tab: &TerminalTab,
    fixture: Option<(&StreamHandle, &str)>,
    ev: &KeyEvent,
    ctx: DispatchCtx,
    tx: &mut Tx,
) -> KeyOutcome {
    let session = &tab.session;
    let DispatchCtx { viewport_rows, option_meta, plugin_takes_chord, mode, ctrl_latched } = ctx;
    let platform = tx.key_platform();
    let action = if tx.key_repeat() { KeyAction::Repeat } else { KeyAction::Press };
    let physical = tx.physical_key();
    let mac = platform == KeyPlatform::Mac;
    // macOS Option as Meta (a setting): the chord is the key it's on, unmodified, with Alt, which
    // the key encoder sends as Esc and the key. A key that types no single character keeps Option.
    let meta = meta_key(ev, option_meta, tx);
    let ev = meta.as_ref().unwrap_or(ev);

    // Mobile touch-bar `Ctrl` latch (`OneShot` / `Locked`): dispatch valid control characters
    // and navigation keys straight to the PTY with `Mods::CTRL` (bypassing desktop shortcuts),
    // while non-control text passes through unmodified and still consumes `OneShot`.
    if ctrl_latched && let Some(latch) = classify_ctrl_latch(ev) {
        let out = match latch {
            CtrlLatchKey::Send(latched) => {
                let mut flags = 0;
                if latched.mods.ctrl && !ctrl_held_on(ev.mods, platform) { flags |= MOD_FORCE_CTRL; }
                if ev.mods.shift && !latched.mods.shift { flags |= MOD_STRIP_SHIFT; }
                if latched.mods.shift && !ev.mods.shift { flags |= MOD_FORCE_SHIFT; }
                send_to_terminal(tab, fixture, &latched, platform, action, physical, flags)
            }
            CtrlLatchKey::PassThroughConsume => send_to_terminal(tab, fixture, ev, platform, action, physical, 0),
        };
        if out == KeyOutcome::ConsumedResetBlink {
            return KeyOutcome::ConsumedCtrlLatch;
        }
    }

    if mode == DispatchMode::ForceTerminal {
        return send_to_terminal(tab, fixture, ev, platform, action, physical, 0);
    }

    let m = ev.mods;

    // F6 and Shift+F6 leave the terminal for the next or previous pane (the app's F6 cycle), so
    // Tab and every other key stay the shell's and the keyboard is never trapped here; Ctrl+F6
    // gives the shell its F6. When a terminal leader key is active, send F6 straight to the PTY
    // and leave focus via `<leader> F6`.
    if mode == DispatchMode::Standard && ev.key == Key::Function(6) {
        if !m.ctrl {
            return KeyOutcome::Ignored;
        }
        let ki = KeyInput { action, ..KeyInput::press(GhosttyKey::F6) };
        record_held_key(tab, action, physical, ki.key, ki.unshifted_codepoint, strip_dropped_mods(m, platform));
        session.send_key(ki);
        return KeyOutcome::ConsumedResetBlink;
    }
    // ⌘C, and Ctrl+Shift+C everywhere (Desktop `terminal.tsx:477`), copy the selection; ⌘C with
    // none leaves the key to the app, while Ctrl+Shift+C with none is consumed without sending
    // SIGINT (matching Desktop's `return true`).
    if Bind::TerminalCopy.matches_tx(ev, tx) {
        if session.selected_text().is_some() {
            copy_selection(session, tx);
            return KeyOutcome::Consumed;
        }
        if logo_held_on(m, platform) {
            return KeyOutcome::Ignored;
        }
        return KeyOutcome::Consumed;
    }

    // On Windows, Ctrl+C with an active selection copies and clears the selection (matching
    // Windows Terminal, VS Code, and the app menu's Edit › Copy), while Ctrl+C with no selection
    // still sends SIGINT to the shell. Off Windows Ctrl+C stays the shell's interrupt.
    if cfg!(target_os = "windows") && Bind::CopySelection.matches_tx(ev, tx) && session.selected_text().is_some() {
        copy_selection(session, tx);
        session.select(SelectionOp::Clear);
        return KeyOutcome::Consumed;
    }

    // A character the layout made with AltGr or Option is text, even where its chord is also an
    // app command's (Ctrl+Alt+[ is MessagePrev, and AltGr+8 types "[" on a German layout).
    if meta.is_none() && let Some(text) = layout_text(ev, platform) {
        reset_view(session);
        let (key, base) = char_to_ghostty_key(text.chars().next().unwrap_or(' '));
        let ki = KeyInput {
            action,
            text: Some(text.to_owned()),
            unshifted_codepoint: Some(base),
            ..KeyInput::press(key)
        };
        record_held_key(tab, action, physical, ki.key, ki.unshifted_codepoint, strip_dropped_mods(m, platform));
        session.send_key(ki);
        if let Some((st, dir)) = fixture {
            echo_fixture_key(st, &KeyEvent { key: ev.key.clone(), mods: rune::Mods::default() }, dir_name(dir));
        }
        return KeyOutcome::ConsumedResetBlink;
    }

    // Ctrl+Break: Windows' console interrupt. Unlike Ctrl+C it can't be ignored, so it stops a
    // program even under a server whose shells start with Ctrl+C turned off.
    if ev.key == Key::Pause && m.ctrl && !m.alt && !m.shift {
        session.send_break();
        return KeyOutcome::ConsumedResetBlink;
    }

    // Find: `Bind::Find` (default Ctrl+F / ⌘F). While unchanged, a program on the alternate screen
    // keeps Ctrl+F (vim, less page with it) and Ctrl+Shift+F (⇧⌘F) still opens Find; once
    // overridden or unbound, only `Bind::Find` triggers it. When a terminal leader key is active,
    // `Bind::Find` goes straight to the shell off macOS (and on macOS under Kitty keyboard
    // protocol); the default Shift+F fallback and `<leader> f` still open Find.
    let primary = primary_mod(m, platform);
    let find_overridden = overrides::is_overridden(Bind::Find);
    let alt_screen = session.snapshot().alt_screen;
    let find_allowed = match mode {
        DispatchMode::Standard => find_overridden || !alt_screen,
        DispatchMode::LeaderActive => {
            mac && session.snapshot().kitty_keyboard_flags == 0 && (find_overridden || !alt_screen)
        }
        DispatchMode::ForceTerminal => false,
    };
    let find_shift_fallback =
        !find_overridden && primary && !m.alt && m.shift && ev.is_command('f');
    if (find_allowed && Bind::Find.matches_tx(ev, tx)) || find_shift_fallback {
        tx.instant();
        return KeyOutcome::OpenFind;
    }

    // Ctrl+Up / Ctrl+Down (⌘ on macOS) jump between the shell's prompts (OSC 133 marks).
    // With a terminal leader key active, let Ctrl+Up/Down (and Kitty ⌘+Up/Down) reach the PTY.
    let prompt_jump_allowed = match mode {
        DispatchMode::Standard => true,
        DispatchMode::LeaderActive => mac && session.snapshot().kitty_keyboard_flags == 0,
        DispatchMode::ForceTerminal => false,
    };
    if prompt_jump_allowed && primary && !m.alt && !m.shift && matches!(ev.key, Key::Up | Key::Down) && !session.snapshot().alt_screen {
        session.scroll(ScrollOp::Prompt(if ev.key == Key::Up { -1 } else { 1 }));
        return KeyOutcome::Consumed;
    }

    if Bind::TerminalPaste.matches_tx(ev, tx) {
        return KeyOutcome::Paste;
    }

    if Bind::TerminalSelectAll.matches_tx(ev, tx) {
        session.select(SelectionOp::All);
        return KeyOutcome::Consumed;
    }

    // `⌘Backspace` kills the line (`\x15`, matching OpenCode Desktop `terminal-key-event.ts`).
    if Bind::TerminalKillLine.matches_tx(ev, tx) {
        let mut ki = KeyInput::press(GhosttyKey::Backspace);
        ki.action = action;
        ki.cmd = true;
        session.send_key(ki);
        return KeyOutcome::ConsumedResetBlink;
    }

    // Other ⌘ chords bubble up (`⌘J`, `⌘W`, `⌘T`, `⌘K`, `⌘1..9`, `⌘,`), as Desktop's
    // `consumeTerminalMetaKey` keeps them from the shell. Off macOS Ctrl is the shell's key, so a
    // Ctrl chord leaves only when it is one of the app's commands (Ctrl+T, Ctrl+K, Ctrl+`). Alt
    // chords do the same: Desktop's keymap listens on the document's capture phase, so its
    // Alt+Up and Alt+Down switch sessions before the terminal sees them.
    // When a terminal leader key is active, let Ctrl/Alt (and Kitty-protocol ⌘) reach the PTY;
    // keep legacy macOS ⌘ bubbling when Kitty keyboard protocol is off.
    let keep_ctrl_f_for_pty = !find_overridden
        && alt_screen
        && m.ctrl
        && (!mac || !m.cmd)
        && !m.shift
        && !m.alt
        && !m.logo
        && (ev.is_command('f')
            || (!mac && Bind::Find.matches_tx(ev, tx))
            || (mac && matches!(&ev.key, Key::Text(t) if t.eq_ignore_ascii_case("f") || t == "\u{06}")));
    let bubble_to_app = match mode {
        DispatchMode::Standard => {
            !keep_ctrl_f_for_pty
                && (logo_held_on(m, platform)
                    || ((m.cmd || m.alt || matches!(ev.key, Key::Function(_)))
                        && takes_from_pane(ev, tx))
                    || plugin_takes_chord)
        }
        DispatchMode::LeaderActive => mac && logo_held_on(m, platform) && session.snapshot().kitty_keyboard_flags == 0,
        DispatchMode::ForceTerminal => false,
    };
    if bubble_to_app {
        return KeyOutcome::Ignored;
    }

    // Shift+arrows move the end of a selection by a cell or a line, as in Windows Terminal;
    // with no selection they're the program's (a shell's own selection, an editor's).
    if m.shift && !m.ctrl && !m.alt && !m.cmd && matches!(ev.key, Key::Left | Key::Right | Key::Up | Key::Down) && session.selected_text().is_some() {
        let (dx, dy) = match ev.key {
            Key::Left => (-1, 0),
            Key::Right => (1, 0),
            Key::Up => (0, -1),
            _ => (0, 1),
        };
        session.select(SelectionOp::Nudge { dx, dy });
        return KeyOutcome::Consumed;
    }
    // `Shift+PageUp` / `Shift+PageDown` / `Shift+Home` / `Shift+End` scroll terminal scrollback.
    if m.shift && !m.ctrl && !m.alt {
        let page = viewport_rows.saturating_sub(2).max(1) as isize;
        let op = match ev.key {
            Key::PageUp => Some(ScrollOp::Delta(-page)),
            Key::PageDown => Some(ScrollOp::Delta(page)),
            Key::Home => Some(ScrollOp::Top),
            Key::End => Some(ScrollOp::Bottom),
            _ => None,
        };
        if let Some(op) = op {
            session.scroll(op);
            return KeyOutcome::Consumed;
        }
    }

    // `Shift+Enter` sends `\x1b\r` unless Kitty keyboard protocol is active (matches Kit's Ghostty config).
    if m.shift && !m.ctrl && !m.alt && ev.key == Key::Enter && session.snapshot().kitty_keyboard_flags == 0 {
        session.write_bytes(b"\x1b\r".to_vec());
        session.scroll(ScrollOp::Bottom);
        return KeyOutcome::ConsumedResetBlink;
    }

    send_to_terminal(tab, fixture, ev, platform, action, physical, 0)
}

fn kitty_reports_events(session: &TabSession) -> bool {
    session.is_attached() && (session.peek().kitty_keyboard_flags & KITTY_REPORT_EVENTS) != 0
}

fn record_held_key(tab: &TerminalTab, action: KeyAction, physical: Option<PhysicalKeyCode>, key: GhosttyKey, unshifted: Option<u32>, mod_flags: u8) {
    if !kitty_reports_events(&tab.session) {
        if !tab.retained.held_keys_empty() {
            tab.retained.clear_held_keys();
        }
        return;
    }
    if action == KeyAction::Press {
        tab.retained.held_keys.borrow_mut().upsert(HeldKey::new(physical, key, unshifted, mod_flags));
    }
}

/// Pops the matching owned held key for a key-up event and builds its `KeyAction::Release`
/// payload (always `text: None`). Returns `None` when unowned or Kitty `report_event_types`
/// is inactive, clearing any stale held entries before matching in the latter case.
pub(crate) fn take_release_key(tab: &TerminalTab, ev: &KeyEvent, option_meta: bool, platform: KeyPlatform, tx: &Tx) -> Option<KeyInput> {
    if tab.retained.held_keys_empty() {
        return None;
    }
    if !kitty_reports_events(&tab.session) {
        tab.retained.clear_held_keys();
        return None;
    }
    let physical = tx.physical_key();
    let (held, need_logical) = {
        let mut held_keys = tab.retained.held_keys.borrow_mut();
        match physical.and_then(|code| held_keys.take_physical(code)) {
            Some(entry) => (Some(entry), false),
            None => (None, physical.is_none() || held_keys.has_unkeyed()),
        }
    };
    let held = match held {
        Some(entry) => entry,
        None if need_logical => {
            let meta = meta_key(ev, option_meta, tx);
            let mapped = map_key_event(meta.as_ref().unwrap_or(ev), platform, KeyAction::Release)?;
            tab.retained.held_keys.borrow_mut().take_logical(physical, mapped.key, mapped.unshifted_codepoint)?
        }
        None => return None,
    };
    let m = ev.mods;
    Some(KeyInput {
        key: held.key,
        action: KeyAction::Release,
        shift: !held.has(MOD_STRIP_SHIFT) && (m.shift || held.has(MOD_FORCE_SHIFT)),
        ctrl: !held.has(MOD_STRIP_CTRL) && (ctrl_held_on(m, platform) || held.has(MOD_FORCE_CTRL)),
        alt: !held.has(MOD_STRIP_ALT) && m.alt,
        cmd: !held.has(MOD_STRIP_CMD) && logo_held_on(m, platform),
        text: None,
        unshifted_codepoint: held.unshifted_codepoint(),
    })
}

fn send_to_terminal(
    tab: &TerminalTab,
    fixture: Option<(&StreamHandle, &str)>,
    ev: &KeyEvent,
    platform: KeyPlatform,
    action: KeyAction,
    physical: Option<PhysicalKeyCode>,
    mod_flags: u8,
) -> KeyOutcome {
    let Some(ki) = map_key_event(ev, platform, action) else { return KeyOutcome::Ignored };
    reset_view(&tab.session);
    record_held_key(tab, action, physical, ki.key, ki.unshifted_codepoint, mod_flags);
    tab.session.send_key(ki);
    if let Some((st, dir)) = fixture {
        echo_fixture_key(st, ev, dir_name(dir));
    }
    KeyOutcome::ConsumedResetBlink
}

enum CtrlLatchKey {
    /// Send this modified/plain `KeyEvent` directly to the PTY and consume `OneShot`.
    Send(KeyEvent),
    /// Non-control text (emoji, CJK, accented letters, `.`, `,`, `!`, `+`, `=`, or multi-char
    /// swipes): send unmodified as normal text and still consume `OneShot`.
    PassThroughConsume,
}

/// Returns the modifier set for a single character with a valid terminal `Ctrl` encoding, or
/// `None` for characters that must pass through as normal text instead of a 0-byte key.
fn ctrl_latched_char_mods(ch: char, base: Mods) -> Option<Mods> {
    match ch {
        // Normalize away mobile auto-capitalize Shift on ASCII letters so Kitty-protocol TUIs
        // receive clean `Ctrl+C`, `Ctrl+L`, etc. rather than `Ctrl+Shift+C`.
        'a'..='z' | 'A'..='Z' => Some(Mods { shift: false, ..base | Mods::CTRL }),
        // Preserve Shift on shifted control punctuation (`Ctrl+?` -> `0x7f`, `Ctrl+_` -> `0x1f`,
        // `Ctrl+@` -> `0x00`, `Ctrl+^` -> `0x1e`) even when IME delivers `Mods::NONE`.
        '@' | '^' | '_' | '?' => Some(base | Mods::CTRL | Mods::SHIFT),
        '[' | '\\' | ']' | ' ' | '/' | '-' | '2'..='8' => {
            Some(Mods { shift: false, ..base | Mods::CTRL })
        }
        _ => None,
    }
}

/// Classifies a soft-keyboard key event while the mobile `Ctrl` latch is active.
fn classify_ctrl_latch(ev: &KeyEvent) -> Option<CtrlLatchKey> {
    if ev.mods.ctrl || ev.mods.cmd || ev.mods.alt {
        return None;
    }
    match &ev.key {
        Key::Escape if ev.mods == Mods::NONE => {
            Some(CtrlLatchKey::Send(KeyEvent { key: Key::Escape, mods: Mods::NONE }))
        }
        Key::Text(s) if !s.is_empty() => {
            let mut chars = s.chars();
            let first = chars.next()?;
            if chars.next().is_none()
                && let Some(mods) = ctrl_latched_char_mods(first, ev.mods)
            {
                Some(CtrlLatchKey::Send(KeyEvent { key: ev.key.clone(), mods }))
            } else {
                Some(CtrlLatchKey::PassThroughConsume)
            }
        }
        Key::Tab
        | Key::Enter
        | Key::Backspace
        | Key::Delete
        | Key::Up
        | Key::Down
        | Key::Left
        | Key::Right
        | Key::Home
        | Key::End
        | Key::PageUp
        | Key::PageDown
        | Key::Function(1..=12) => {
            Some(CtrlLatchKey::Send(KeyEvent { key: ev.key.clone(), mods: ev.mods | Mods::CTRL }))
        }
        _ => None,
    }
}

/// Clears the selection and returns to the live screen before input reaches the shell.
pub(crate) fn reset_view(session: &TabSession) {
    session.select(SelectionOp::Clear);
    if !session.snapshot().scrollbar.at_bottom {
        session.scroll(ScrollOp::Bottom);
    }
}

/// Copies the selection as text, with an HTML version beside it (colours and styles inline) for
/// documents and mail.
pub fn copy_selection(session: &TabSession, tx: &mut Tx) {
    let Some(text) = session.selected_text() else { return };
    match session.selected_html() {
        Some(html) => tx.copy_rich(rune::ClipboardContent::new(text).with_html(html)),
        None => tx.copy(text),
    }
}

/// Thin generic clipboard helper for hosts implementing [`TerminalSurfaceHost::read_clipboard_for_paste`].
pub fn read_clipboard_into_terminal<H: TerminalSurfaceHost + 'static>(ws_key: String, tab_id: String, tx: &mut Tx) {
    tx.read_clipboard(move |app: &mut H, content, tx| {
        let text = content.text();
        if text.is_empty() {
            return;
        }
        crate::paste::paste_into_terminal(app, &ws_key, &tab_id, text.to_owned(), tx);
    });
}

/// What the input method is composing at the terminal's cursor, drawn over the grid until it
/// commits; `cursor` is the byte range of its caret or selection.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Preedit {
    pub text: String,
    pub cursor: Option<(usize, usize)>,
}

/// The input method's events for the terminal that has the keyboard: a composition shows at the
/// cursor; committed text goes to the shell, while multi-line commits and control sequences
/// (dictation, clipboard history) return [`ImeOutcome::Paste`] for the paste guard.
pub fn dispatch_ime(tab: &mut TerminalTab, ime: &Ime, ctrl_latched: bool) -> ImeOutcome {
    match ime {
        Ime::Preedit(text, cursor, ..) => {
            if !text.is_empty() {
                if tab.preedit.is_none() {
                    tab.session.interact();
                }
                reset_view(&tab.session);
            }
            let next = (!text.is_empty()).then(|| Preedit { text: text.clone(), cursor: *cursor });
            let changed = tab.preedit != next;
            tab.preedit = next;
            if changed || !text.is_empty() { ImeOutcome::Consumed } else { ImeOutcome::Ignored }
        }
        Ime::Commit(text) if !text.is_empty() => {
            tab.preedit = None;
            let session = &tab.session;
            reset_view(session);
            if ctrl_latched {
                let mut chars = text.chars();
                if let Some(ch) = chars.next()
                    && chars.next().is_none()
                    && let Some(mods) = ctrl_latched_char_mods(ch, Mods::NONE)
                    && let Some(ki) = map_key_event(&KeyEvent { key: Key::Text(text.clone()), mods }, KeyPlatform::current(), KeyAction::Press)
                {
                    session.send_key(ki);
                    return ImeOutcome::ConsumedCtrlLatch;
                }
            }
            if text.contains(['\n', '\r'])
                || text.contains("\x1b[201~")
                || text.chars().any(|c| c.is_control() && c != '\t')
            {
                return ImeOutcome::Paste(text.clone());
            }
            session.write_bytes(text.as_bytes().to_vec());
            if let Some(st) = tab.backend.fixture_stream() {
                st.feed(text.as_bytes());
            }
            if ctrl_latched { ImeOutcome::ConsumedCtrlLatch } else { ImeOutcome::Consumed }
        }
        Ime::Disabled => {
            tab.preedit = None;
            ImeOutcome::Ignored
        }
        _ => ImeOutcome::Ignored,
    }
}

/// `ev` as Meta and the key Option is on, when `on` and `ev` is an Option chord on macOS.
fn meta_key(ev: &KeyEvent, on: bool, tx: &Tx) -> Option<KeyEvent> {
    let m = ev.mods;
    if !(on && tx.key_platform() == KeyPlatform::Mac && m.alt && !m.ctrl && !m.cmd && matches!(ev.key, Key::Text(_))) {
        return None;
    }
    let base = tx.key_base().filter(|c| !c.is_control())?;
    let base = if m.shift { base.to_uppercase().collect() } else { base.to_string() };
    Some(KeyEvent { key: Key::Text(base), mods: m })
}

/// A character the keyboard layout typed with AltGr (Ctrl+Alt on Windows, where Rune hands a
/// Ctrl chord over as text only when the layout made a character with it) or with macOS's
/// Option: text, the modifiers spent on it. Alt alone elsewhere stays Meta, as in every
/// terminal; Linux's AltGr arrives with no Alt at all.
fn layout_text(ev: &KeyEvent, platform: KeyPlatform) -> Option<&str> {
    let Key::Text(s) = &ev.key else { return None };
    let m = ev.mods;
    let spent = if platform == KeyPlatform::Mac { m.alt && !m.ctrl && !m.cmd } else { m.ctrl && m.alt };
    (spent && !s.is_empty() && !s.chars().any(char::is_control)).then_some(s.as_str())
}

fn echo_fixture_key(st: &StreamHandle, ev: &KeyEvent, short_dir: &str) {
    if ev.mods.ctrl || ev.mods.alt || ev.mods.cmd {
        return;
    }
    match &ev.key {
        Key::Enter => st.feed(
            format!(
                "\r\n\x1b[1;34m~/{short_dir}\x1b[0m \x1b[38;5;245mgit:(\x1b[1;36mmain\x1b[0;38;5;245m)\x1b[0m \x1b[1;32m\u{276f}\x1b[0m "
            )
            .as_bytes(),
        ),
        Key::Backspace => st.feed(b"\x08 \x08"),
        Key::Text(s) if !s.is_empty() => st.feed(s.as_bytes()),
        _ => {}
    }
}

fn map_key_event(ev: &KeyEvent, platform: KeyPlatform, action: KeyAction) -> Option<KeyInput> {
    let m = ev.mods;
    let ctrl = ctrl_held_on(m, platform);
    let logo = logo_held_on(m, platform);
    let (key, text, unshifted) = match &ev.key {
        Key::Enter => (GhosttyKey::Enter, None, Some('\r' as u32)),
        Key::Backspace => (GhosttyKey::Backspace, None, Some(0x7f)),
        Key::Delete => (GhosttyKey::Delete, None, None),
        Key::Tab => (GhosttyKey::Tab, None, Some('\t' as u32)),
        Key::Escape => (GhosttyKey::Escape, None, Some(0x1b)),
        Key::Up => (GhosttyKey::ArrowUp, None, None),
        Key::Down => (GhosttyKey::ArrowDown, None, None),
        Key::Left => (GhosttyKey::ArrowLeft, None, None),
        Key::Right => (GhosttyKey::ArrowRight, None, None),
        Key::Home => (GhosttyKey::Home, None, None),
        Key::End => (GhosttyKey::End, None, None),
        Key::PageUp => (GhosttyKey::PageUp, None, None),
        Key::PageDown => (GhosttyKey::PageDown, None, None),
        Key::Function(n @ 1..=12) => (F_KEYS[(n - 1) as usize], None, None),
        // Off macOS a Ctrl chord arrives as `Key::Command` (Ctrl is the primary key there); the shell
        // reads it as the control character.
        Key::Command(c) => {
            let (gk, base_cp) = char_to_ghostty_key(*c);
            (gk, None, Some(base_cp))
        }
        Key::Text(s) if !s.is_empty() => {
            let mut chars = s.chars();
            let first = chars.next()?;
            if chars.next().is_none() {
                let folded = if ctrl {
                    match first {
                        '\0' => ' ',
                        '\u{01}'..='\u{1a}' => char::from(first as u8 + 0x60),
                        _ => first,
                    }
                } else {
                    first
                };
                let (gk, base_cp) = char_to_ghostty_key(folded);
                let txt = (!ctrl && !m.alt && !logo).then(|| s.clone());
                (gk, txt, Some(base_cp))
            } else {
                (GhosttyKey::Unidentified, Some(s.clone()), Some(first as u32))
            }
        }
        _ => return None,
    };

    Some(KeyInput {
        key,
        action,
        shift: m.shift,
        ctrl,
        alt: m.alt,
        cmd: logo,
        text,
        unshifted_codepoint: unshifted,
    })
}

const F_KEYS: [GhosttyKey; 12] = [G::F1, G::F2, G::F3, G::F4, G::F5, G::F6, G::F7, G::F8, G::F9, G::F10, G::F11, G::F12];
const LETTERS: [GhosttyKey; 26] = [
    G::A, G::B, G::C, G::D, G::E, G::F, G::G, G::H, G::I, G::J, G::K, G::L, G::M, G::N, G::O, G::P, G::Q, G::R,
    G::S, G::T, G::U, G::V, G::W, G::X, G::Y, G::Z,
];
const DIGITS: [GhosttyKey; 10] =
    [G::Digit0, G::Digit1, G::Digit2, G::Digit3, G::Digit4, G::Digit5, G::Digit6, G::Digit7, G::Digit8, G::Digit9];
/// The US layout's shifted digit row, indexed by the digit it shares a key with.
const SHIFTED_DIGITS: &str = ")!@#$%^&*(";

/// The US-layout key `ch` is on and that key's unshifted codepoint.
fn char_to_ghostty_key(ch: char) -> (GhosttyKey, u32) {
    let lower = ch.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return (LETTERS[usize::from(lower as u8 - b'a')], lower as u32);
    }
    if let Some(d) = ch.to_digit(10).or_else(|| SHIFTED_DIGITS.find(ch).map(|i| i as u32)) {
        return (DIGITS[d as usize], '0' as u32 + d);
    }
    let (gk, base) = match ch {
        ' ' => (G::Space, ' '),
        '-' | '_' => (G::Minus, '-'),
        '=' | '+' => (G::Equal, '='),
        '[' | '{' => (G::BracketLeft, '['),
        ']' | '}' => (G::BracketRight, ']'),
        '\\' | '|' => (G::Backslash, '\\'),
        ';' | ':' => (G::Semicolon, ';'),
        '\'' | '"' => (G::Quote, '\''),
        ',' | '<' => (G::Comma, ','),
        '.' | '>' => (G::Period, '.'),
        '/' | '?' => (G::Slash, '/'),
        '`' | '~' => (G::Backquote, '`'),
        _ => return (G::Unidentified, ch as u32),
    };
    (gk, base as u32)
}
