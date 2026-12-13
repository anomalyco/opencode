//! Keyboard, IME, and Wayland/X11 host-clipboard input routing for [`BrowserHost`].

use rune::{Ime, Key, KeyEvent};

use crate::keys::{is_shell_shortcut, named_key_str, page_zoom_dir};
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

    pub(crate) fn forward_key(&mut self, tab_id: u64, ev: &KeyEvent, down: bool) -> KeyForward {
        if self.tab(tab_id).is_some_and(|t| t.prompts.has_blocking_modal()) {
            return KeyForward::Ignored;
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
        if self.shell_shortcut.map_or_else(|| is_shell_shortcut(ev), |f| f(ev)) {
            return KeyForward::Ignored;
        }
        if let Some(dir) = page_zoom_dir(ev) {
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
                return if down { KeyForward::PasteHost } else { KeyForward::Forwarded };
            }
            if let Key::Command(c) = ev.key
                && no_extra_mods
            {
                match c {
                    'c' if !ev.mods.shift => {
                        if down {
                            self.send(HostMsg::CopySelection { tab_id, cut: false });
                        }
                        return KeyForward::Forwarded;
                    }
                    'x' if !ev.mods.shift => {
                        if down {
                            self.send(HostMsg::CopySelection { tab_id, cut: true });
                        }
                        return KeyForward::Forwarded;
                    }
                    'v' => return if down { KeyForward::PasteHost } else { KeyForward::Forwarded },
                    _ => {}
                }
            }
        }
        if let Key::Command(c) = ev.key
            && no_extra_mods
        {
            if c == 'r' {
                if down {
                    if ev.mods.shift {
                        self.reload_ignore_cache(tab_id);
                    } else {
                        self.reload(tab_id);
                    }
                    return KeyForward::StateChanged;
                }
                return KeyForward::Forwarded;
            }
            let cmd = match c {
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
                    self.send(HostMsg::EditCmd { tab_id, cmd: cmd.into() });
                }
                return KeyForward::Forwarded;
            }
        }
        if down && !cfg!(target_os = "macos") && ev.mods.ctrl && !ev.mods.alt && !ev.mods.cmd && ev.key == Key::Function(5) {
            self.reload_ignore_cache(tab_id);
            return KeyForward::StateChanged;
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
