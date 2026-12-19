//! Keyboard, IME, and Wayland/X11 host-clipboard input routing for [`BrowserHost`].

use std::sync::atomic::Ordering;

use rune::{Ime, Key, KeyEvent, Tx};

use crate::keys::{
    PageReload, is_page_edit_shortcut, is_page_edit_shortcut_tx, is_shell_shortcut, modifier_key_str,
    named_key_str, page_reload_kind, page_zoom_dir,
};
use crate::protocol::{HostMsg, pack_mods};

use super::BrowserHost;

#[cfg(target_os = "linux")]
fn host_is_wayland() -> bool {
    static IS_WAYLAND: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *IS_WAYLAND.get_or_init(|| {
        if std::env::var_os("WINIT_UNIX_BACKEND").is_some_and(|v| v.eq_ignore_ascii_case("x11")) {
            return false;
        }
        std::env::var_os("WAYLAND_DISPLAY").is_some_and(|v| !v.is_empty())
            || std::env::var_os("WAYLAND_SOCKET").is_some_and(|v| !v.is_empty())
    })
}

/// Normalized logical key identity for swallowing matching key-ups after an intercepted shortcut
/// key-down, even if modifiers (`Ctrl`/`Cmd`/`Shift`) are released first. Matches logical keys
/// only (`rune::KeyEvent` carries no physical scancode, so non-Latin layouts releasing `Ctrl`
/// before the character key may still emit a logical key-up).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum SuppressedKey {
    Char(char),
    Insert,
    Delete,
    /// `Ctrl+F6` (or `Ctrl+Shift+F6`) key-down forwarded as `F6` to this tab; keep matching its
    /// key-up even if `Ctrl` is released first (cleared on key-up, blur, or tab switch/close).
    F6Forwarded(u64),
}

fn suppressed_key_for(key: &Key) -> Option<SuppressedKey> {
    match key {
        Key::Command(c) => Some(SuppressedKey::Char(c.to_ascii_lowercase())),
        Key::Text(s) => {
            let mut chars = s.chars();
            let ch = chars.next()?;
            chars.next().is_none().then_some(SuppressedKey::Char(ch.to_ascii_lowercase()))
        }
        Key::Insert => Some(SuppressedKey::Insert),
        Key::Delete => Some(SuppressedKey::Delete),
        _ => None,
    }
}

/// Result of forwarding a keyboard event to a browser tab.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum KeyForward {
    /// Not handled by the browser surface (e.g. a shell shortcut or blocked by a modal).
    Ignored,
    /// Sent directly to the browser engine; no Rune view state changed (`tx.live_only()`).
    Forwarded,
    /// Mutated browser-pane UI state (zoom, inspect, reload); requires a Rune view commit.
    StateChanged,
    /// Paste should read Rune's host clipboard and send `HostMsg::PasteText` (#1308).
    PasteHost,
}

impl BrowserHost {
    pub fn set_shell_shortcut(&mut self, check: fn(&KeyEvent, &Tx) -> bool) {
        self.shell_shortcut = Some(check);
    }

    /// Records whether the owning window's multi-stroke chord machine awaits a continuation stroke.
    pub fn set_sequence_pending(&self, pending: bool) {
        self.sequence_pending.store(pending, Ordering::Release);
    }

    /// Whether browser text Copy/Cut/Paste should route through Rune's host clipboard instead of
    /// CEF's native clipboard. Active on Linux when Rune runs on Wayland while CEF runs under X11
    /// Ozone (XWayland), where CEF touching the X11 clipboard breaks the Wayland host clipboard
    /// until a window focus cycle (#1308).
    pub fn uses_host_clipboard(&self) -> bool {
        #[cfg(target_os = "linux")]
        {
            host_is_wayland() && self.caps.host_clipboard() && self.caps.x11_clipboard()
        }
        #[cfg(not(target_os = "linux"))]
        {
            false
        }
    }

    /// Sends plain text read from Rune's host clipboard to `tab_id` without reading CEF's clipboard.
    pub fn paste_host_clipboard(&mut self, tab_id: u64, text: &str) {
        let known = self.has_tab(tab_id) || self.popup_tab_id() == Some(tab_id);
        if text.is_empty() || !known {
            return;
        }
        self.send(HostMsg::PasteText { tab_id, text: text.to_owned() });
    }

    /// Confirms that the host wrote a cut selection to the OS clipboard so the engine may delete it.
    pub fn confirm_cut(&mut self, tab_id: u64, token: u64) {
        let known = self.has_tab(tab_id) || self.popup_tab_id() == Some(tab_id);
        if !known {
            return;
        }
        self.send(HostMsg::ConfirmCut { tab_id, token });
    }

    /// Reports whether the host wrote a page `navigator.clipboard.writeText()` payload to the OS
    /// clipboard so the engine can settle the originating page `Promise` (#70903).
    pub fn confirm_clipboard_write(&mut self, tab_id: u64, token: u64, ok: bool) {
        self.send(HostMsg::ConfirmClipboardWrite { tab_id, token, ok });
    }

    pub fn ime(&mut self, ime: &Ime) -> bool {
        let Some(tab_id) = self.popup_tab_id().filter(|_| self.popup_focused()).or(self.focused_tab) else {
            return false;
        };
        match ime {
            Ime::Commit(s) => {
                if let Some(t) = self.tab_mut(tab_id) {
                    t.prompts.record_document_input();
                }
                self.send(HostMsg::Ime { tab_id, commit: Some(s.clone()), preedit: None });
                true
            }
            Ime::Preedit(s, ..) => {
                self.send(HostMsg::Ime { tab_id, commit: None, preedit: Some(s.clone()) });
                true
            }
            _ => false,
        }
    }

    pub fn clear_suppressed_keys(&mut self) {
        self.suppressed_keys.clear();
    }

    /// Whether `ev` is `Ctrl+F6` (or `Ctrl+Shift+F6`), which strips `Ctrl` and forwards `F6` to
    /// the page rather than invoking Rune's `F6` landmark cycle.
    pub fn is_ctrl_f6_passthrough(ev: &KeyEvent) -> bool {
        ev.key == Key::Function(6)
            && ev.mods.ctrl
            && !ev.mods.alt
            && !ev.mods.logo
            && (!cfg!(target_os = "macos") || !ev.mods.cmd)
    }

    /// Synchronously predicts the [`crate::EmbedKeyOutcome`] of [`Self::embed_key`] for a detached
    /// auxiliary window whose `AppHandle::update_if` queues asynchronously and returns `()`.
    pub fn predict_embed_key(
        ev: &KeyEvent,
        down: bool,
        has_blocking_modal: bool,
        host_clipboard: bool,
        f6_forwarded: bool,
        claimed_shortcut: bool,
        sequence_pending: bool,
    ) -> crate::EmbedKeyOutcome {
        use crate::EmbedKeyOutcome;
        if has_blocking_modal {
            return EmbedKeyOutcome::Ignored;
        }
        if matches!(ev.key, Key::Modifier { .. }) {
            return if modifier_key_str(&ev.key).is_some() {
                EmbedKeyOutcome::Handled
            } else {
                EmbedKeyOutcome::Ignored
            };
        }
        if ev.key == Key::Function(6) {
            if !down && f6_forwarded {
                return EmbedKeyOutcome::Handled;
            }
            if sequence_pending {
                return EmbedKeyOutcome::Ignored;
            }
            if !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.logo {
                return EmbedKeyOutcome::Ignored;
            }
            if Self::is_ctrl_f6_passthrough(ev) {
                return if down {
                    EmbedKeyOutcome::Handled
                } else {
                    EmbedKeyOutcome::Ignored
                };
            }
        }
        if claimed_shortcut || (sequence_pending && !matches!(ev.key, Key::Modifier { .. })) {
            return EmbedKeyOutcome::Ignored;
        }
        if !is_page_edit_shortcut(ev) && page_zoom_dir(ev).is_some() {
            return EmbedKeyOutcome::Handled;
        }
        if host_clipboard {
            if ev.key == Key::Insert
                && ev.mods.ctrl
                && !ev.mods.shift
                && !ev.mods.alt
                && !ev.mods.logo
            {
                return EmbedKeyOutcome::Handled;
            }
            if ev.key == Key::Insert
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.cmd
                && !ev.mods.alt
                && !ev.mods.logo
            {
                return if down {
                    EmbedKeyOutcome::PasteHost
                } else {
                    EmbedKeyOutcome::Handled
                };
            }
            let no_extra_mods = !ev.mods.alt
                && if cfg!(target_os = "macos") {
                    !ev.mods.ctrl
                } else {
                    !ev.mods.logo
                };
            if let Key::Command(c) = ev.key
                && no_extra_mods
                && c.eq_ignore_ascii_case(&'v')
            {
                return if down {
                    EmbedKeyOutcome::PasteHost
                } else {
                    EmbedKeyOutcome::Handled
                };
            }
        }
        let encodes = matches!(ev.key, Key::Text(_) | Key::Command(_))
            || (matches!(ev.key, Key::Function(1..=12)) && !ev.mods.alt)
            || named_key_str(&ev.key).is_some();
        if encodes {
            EmbedKeyOutcome::Handled
        } else {
            EmbedKeyOutcome::Ignored
        }
    }

    fn record_suppressed_key(&mut self, key: &Key) {
        if let Some(sk) = suppressed_key_for(key) {
            self.suppressed_keys.insert(sk);
        }
    }

    pub(crate) fn forward_key(
        &mut self,
        tab_id: u64,
        ev: &KeyEvent,
        down: bool,
        tx: &Tx,
        check_pending: bool,
    ) -> KeyForward {
        if self.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
            if !down && ev.key == Key::Function(6) {
                self.suppressed_keys
                    .remove(&SuppressedKey::F6Forwarded(tab_id));
            }
            return KeyForward::Ignored;
        }
        // A modifier pressed or released on its own goes to the page as a key of its own, so a
        // page's Shift (or Control, Alt, Meta) `keydown` / `keyup` fires as in a browser. The
        // press comes from the window's `on_key` (`surface_modifier_down`), the release from the
        // surface's `on_key_up`; `pressed` says which it is.
        if let Key::Modifier { pressed, .. } = ev.key {
            let Some(name) = modifier_key_str(&ev.key) else { return KeyForward::Ignored };
            self.send(HostMsg::Key {
                tab_id,
                down: pressed,
                text: None,
                named: Some(name.to_owned()),
                mods: pack_mods(ev.mods),
            });
            return KeyForward::Forwarded;
        }
        if !down
            && let Some(sk) = suppressed_key_for(&ev.key)
            && self.suppressed_keys.remove(&sk)
        {
            return KeyForward::Forwarded;
        }
        if ev.key == Key::Escape
            && !(ev.mods.ctrl || ev.mods.cmd || ev.mods.alt || ev.mods.shift)
            && self.tab(tab_id).is_some_and(|t| t.inspecting)
        {
            if down {
                self.toggle_inspect(tab_id);
                return KeyForward::StateChanged;
            }
            return KeyForward::Forwarded;
        }
        // F6 and Shift+F6 leave the browser surface for Rune's landmark cycle (matching
        // `terminal-surface`) so a page cannot trap keyboard focus; Ctrl+F6 forwards plain F6
        // (and Ctrl+Shift+F6 forwards Shift+F6) to the page.
        let pending_seq = check_pending && self.sequence_pending.load(Ordering::Acquire);
        if ev.key == Key::Function(6) {
            if !down
                && self
                    .suppressed_keys
                    .remove(&SuppressedKey::F6Forwarded(tab_id))
            {
                let mut mods = ev.mods;
                mods.ctrl = false;
                mods.cmd = false;
                self.send(HostMsg::Key {
                    tab_id,
                    down: false,
                    text: None,
                    named: Some("F6".to_owned()),
                    mods: pack_mods(mods),
                });
                return KeyForward::Forwarded;
            }
            if pending_seq {
                return KeyForward::Ignored;
            }
            if !ev.mods.ctrl && !ev.mods.cmd && !ev.mods.alt && !ev.mods.logo {
                return KeyForward::Ignored;
            }
            if Self::is_ctrl_f6_passthrough(ev) {
                if !down {
                    return KeyForward::Ignored;
                }
                self.suppressed_keys
                    .insert(SuppressedKey::F6Forwarded(tab_id));
                let mut mods = ev.mods;
                mods.ctrl = false;
                mods.cmd = false;
                self.send(HostMsg::Key {
                    tab_id,
                    down: true,
                    text: None,
                    named: Some("F6".to_owned()),
                    mods: pack_mods(mods),
                });
                return KeyForward::Forwarded;
            }
        }
        if (pending_seq && !matches!(ev.key, Key::Modifier { .. }))
            || self.shell_shortcut.map_or_else(|| is_shell_shortcut(ev, tx), |f| f(ev, tx))
        {
            return KeyForward::Ignored;
        }
        let page_edit = is_page_edit_shortcut_tx(ev, tx);
        if !page_edit && let Some(dir) = page_zoom_dir(ev) {
            if down {
                self.reset_zoom_wheel(tab_id);
                self.step_zoom(tab_id, dir);
                return KeyForward::StateChanged;
            }
            return KeyForward::Forwarded;
        }
        let no_extra_mods =
            !ev.mods.alt && if cfg!(target_os = "macos") { !ev.mods.ctrl } else { !ev.mods.logo };
        if self.uses_host_clipboard() {
            if ev.key == Key::Delete
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.cmd
                && !ev.mods.alt
                && !ev.mods.logo
            {
                if down {
                    self.record_suppressed_key(&ev.key);
                    self.send(HostMsg::CopySelection { tab_id, cut: true });
                }
                return KeyForward::Forwarded;
            }
            if ev.key == Key::Insert
                && ev.mods.ctrl
                && !ev.mods.shift
                && !ev.mods.alt
                && !ev.mods.logo
            {
                if down {
                    self.record_suppressed_key(&ev.key);
                    self.send(HostMsg::CopySelection { tab_id, cut: false });
                }
                return KeyForward::Forwarded;
            }
            if ev.key == Key::Insert
                && ev.mods.shift
                && !ev.mods.ctrl
                && !ev.mods.cmd
                && !ev.mods.alt
                && !ev.mods.logo
            {
                if down {
                    self.record_suppressed_key(&ev.key);
                    return KeyForward::PasteHost;
                }
                return KeyForward::Forwarded;
            }
            if let Key::Command(c) = ev.key
                && no_extra_mods
            {
                match c.to_ascii_lowercase() {
                    'c' if !ev.mods.shift => {
                        if down {
                            self.record_suppressed_key(&ev.key);
                            self.send(HostMsg::CopySelection { tab_id, cut: false });
                        }
                        return KeyForward::Forwarded;
                    }
                    'x' if !ev.mods.shift => {
                        if down {
                            self.record_suppressed_key(&ev.key);
                            self.send(HostMsg::CopySelection { tab_id, cut: true });
                        }
                        return KeyForward::Forwarded;
                    }
                    'v' => {
                        if down {
                            self.record_suppressed_key(&ev.key);
                            return KeyForward::PasteHost;
                        }
                        return KeyForward::Forwarded;
                    }
                    _ => {}
                }
            }
        }
        if !page_edit && let Some(kind) = page_reload_kind(ev, tx) {
            if down {
                self.record_suppressed_key(&ev.key);
                match kind {
                    PageReload::Normal => self.reload(tab_id),
                    PageReload::IgnoreCache => self.reload_ignore_cache(tab_id),
                }
                return KeyForward::StateChanged;
            }
            return KeyForward::Forwarded;
        }
        if let Key::Command(c) = ev.key
            && no_extra_mods
        {
            let cmd = match c.to_ascii_lowercase() {
                'a' if !ev.mods.shift => Some("select_all"),
                'c' if !ev.mods.shift => Some("copy"),
                'v' if ev.mods.shift && self.caps.host_clipboard() => Some("paste_plain"),
                'v' if !ev.mods.shift => Some("paste"),
                'x' if !ev.mods.shift => Some("cut"),
                'z' if ev.mods.shift => Some("redo"),
                'z' => Some("undo"),
                _ => None,
            };
            if let Some(cmd) = cmd {
                if down {
                    self.record_suppressed_key(&ev.key);
                    self.send(HostMsg::EditCmd { tab_id, cmd: cmd.into() });
                }
                return KeyForward::Forwarded;
            }
        }
        // Every other chord and the function keys go to the page, as official leaves them there
        // (`keys.ts` `pageShortcut` forwards only the shell's own): Ctrl+P / S / U, Ctrl+Shift+I,
        // F1-F12. The engine refuses Chrome's own command for each (#767), so only the page sees
        // them. Alt+F4 still closes the window.
        let (text, named) = match &ev.key {
            Key::Text(s) => (Some(s.clone()), None),
            Key::Command(c) => (Some(c.to_string()), None),
            Key::Function(n @ 1..=12) if !ev.mods.alt => (None, Some(format!("F{n}"))),
            other => (None, named_key_str(other).map(str::to_owned)),
        };
        if text.is_none() && named.is_none() {
            return KeyForward::Ignored;
        }
        self.send(HostMsg::Key {
            tab_id,
            down,
            text,
            named,
            mods: pack_mods(ev.mods),
        });
        KeyForward::Forwarded
    }
}
