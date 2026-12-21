//! Desktop host adapter for `opencode-code-view` (`crates/opencode-code-view`).

pub use opencode_code_view::*;
pub use opencode_code_view::diff::{find as diff_find, state as diff_state, view as diff_view};
pub use opencode_code_view::file::{state as file_state, view as file_view};

use rune::{KeyEvent, Tx};

use crate::keymap::Bind;

/// Desktop keybinding adapter for `opencode_code_view::KeyMatch`.
#[derive(Clone, Copy, Default)]
pub struct DesktopKeys;

impl KeyMatch for DesktopKeys {
    fn is_find(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !crate::keys::is_bare_escape(ev, tx) && Bind::Find.matches_tx(ev, tx)
    }

    fn is_copy_selection(&self, ev: &KeyEvent, tx: &Tx) -> bool {
        !crate::keys::is_bare_escape(ev, tx) && Bind::CopySelection.matches_tx(ev, tx)
    }
}
