use rune::{Key, KeyEvent, Tx};
use session_view::composer::ComposerHost as _;

use crate::App;
use crate::keymap::Bind;
use crate::pickers::PickerHost as _;
use crate::send::SubmitMode;

impl App {
    /// Runs one of the composer's five prompt shortcuts ([`Bind::PROMPT`]). Returns `true` when
    /// `bind` is a prompt shortcut (including key-repeat suppression on submit binds).
    pub(crate) fn dispatch_prompt_bind(&mut self, bind: Bind, tx: &mut Tx) -> bool {
        if self.dock_shown() || self.composer.is_composing() {
            return false;
        }
        match bind {
            Bind::SubmitFirst => {
                if !tx.key_repeat() {
                    self.submit_mode(SubmitMode::QueueFirst, tx);
                }
                true
            }
            Bind::SubmitInPlace => {
                if !tx.key_repeat() {
                    self.submit_mode(SubmitMode::InPlace, tx);
                }
                true
            }
            Bind::SubmitAlternate => {
                if !tx.key_repeat() {
                    self.submit_mode(SubmitMode::Alternate, tx);
                }
                true
            }
            Bind::Submit => {
                if !tx.key_repeat() {
                    self.send(tx);
                }
                true
            }
            Bind::Newline => {
                self.composer.insert("\n");
                self.composer_on_change(tx);
                true
            }
            _ => false,
        }
    }

    fn dispatch_prompt_key(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        Bind::PROMPT
            .into_iter()
            .find(|bind| bind.matches_tx(ev, tx))
            .is_some_and(|bind| self.dispatch_prompt_bind(bind, tx))
    }

    pub(super) fn composer_on_key_inner(&mut self, ev: &KeyEvent, tx: &mut Tx) -> bool {
        crate::tab_hints::key_down(self, ev, tx);
        if crate::session::composer::goal::rewriting(self) {
            if ev.key == Key::Escape && !tx.key_repeat() {
                crate::session::composer::goal::cancel_rewrite(self, tx);
            }
            return true;
        }
        if crate::session::composer::goal::confirming(self) {
            if !tx.key_repeat() {
                match ev.key {
                    Key::Escape => crate::session::composer::goal::dismiss_confirm(self, tx),
                    Key::Enter => crate::session::composer::goal::confirm_send(self, tx),
                    _ => {}
                }
            }
            return true;
        }
        if crate::keys::field_overlay_key(self, ev, tx) {
            return true;
        }
        // A pending sequence owns its continuation. A fresh Return belongs to touch
        // or the highlighted suggestion before it can start a new sequence.
        let fresh_return = ev.key == Key::Enter && !crate::key_sequence::is_pending(self);
        if !fresh_return && !self.composer.is_composing() && crate::key_sequence::field_key(self, ev, tx) {
            return true;
        }
        // editor.tsx:343, 387-395: on touch, Return writes a line and Mod+Return submits (never stops).
        if ev.key == Key::Enter && self.composer_docked_actions() && !self.composer.is_composing() {
            if ev.mods.cmd || ev.mods.ctrl {
                if !tx.key_repeat() {
                    self.send(tx);
                }
            } else {
                self.composer.insert("\n");
                self.composer_on_change(tx);
            }
            return true;
        }
        if self.suggest_key(ev, tx)
            || (fresh_return && !self.composer.is_composing() && crate::key_sequence::field_key(self, ev, tx))
            || crate::escape::secret(self, ev, tx)
            // Match the window handler: cancel recording before shell exit, edit cancel or Stop.
            || (ev.key == Key::Escape && crate::dictation::is_active(self) && crate::dictation::key(self, ev, tx))
            || self.add_key(ev, tx)
            || self.draft_location_key(ev, tx)
            || crate::subagents::reply::esc(self, ev, tx)
            || self.queue_edit_key(ev, tx)
            || crate::stop::key(self, ev, tx)
        {
            return true;
        }
        if ev.key == Key::Escape && !self.route_busy() && crate::status_toast::key(self, ev, tx) {
            return true;
        }
        // Escape closes the topmost layer and the caret stays put: a contenteditable keeps focus
        // on Escape, so Desktop's composer never drops the keys that follow.
        if ev.key == Key::Escape {
            crate::escape::key(self, ev, tx);
            return true;
        }
        if crate::keys::global(self, ev, tx) {
            return true;
        }
        // The prompt keeps ⌘Z and ⇧⌘Z while it has typing to undo or redo; past that they reach
        // the archives, as they would with nothing focused.
        if let Some(redo) = crate::undo::undo_chord(ev) {
            let (undos, redos) = self.composer.history_len();
            if (if redo { redos } else { undos }) == 0
                && !self.composer.is_composing()
                && crate::undo::key(self, ev, tx)
            {
                return true;
            }
        }
        if !self.composer.is_composing()
            && !crate::keys::yields_to_layout_text(ev, tx)
            && self.dispatch_prompt_key(ev, tx)
        {
            return true;
        }
        if crate::shortcuts::dispatch_shortcut(self, ev, tx, false, true)
            || (!crate::keys::yields_to_layout_text(ev, tx)
                && self.pickers().open().is_none()
                && self.picker_key(ev, tx))
            || self.history_key(ev, tx)
        {
            return true;
        }
        #[cfg(not(target_arch = "wasm32"))]
        if crate::type_to_compose::is_paste_key(ev, tx) {
            crate::type_to_compose::request_paste_focused(self, tx);
            return true;
        }
        // Swallow unmatched Enter outside IME composition so Rune's default `TextEdit` Enter
        // handler (`on_submit` / Shift+Enter newline) never bypasses remapped or unbound shortcuts.
        ev.key == Key::Enter && !self.composer.is_composing()
    }
}
