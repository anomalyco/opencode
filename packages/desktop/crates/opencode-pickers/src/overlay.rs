//! Bind picker callbacks to the menu that rendered them. A dismissed row and
//! its replacement can have identical model keys but belong to different editors.

use std::sync::Arc;

use rune::{KeyEvent, TextEdit, Tx};

use super::{Kind, PickerHost, Pickers, menu::Target};

/// A callback keeps only its menu identity, never the selection it might update.
#[derive(Clone)]
pub(super) struct Guard {
    kind: Option<Kind>,
    scope: Option<Arc<str>>,
}

impl Pickers {
    /// Captures the current menu kind and composer for a child event handler.
    pub(super) fn guard(&self) -> Guard {
        let scope = match self.menu.target() {
            Target::Main => None,
            Target::Embedded { scope, .. } => Some(scope.clone()),
        };
        Guard { kind: self.open(), scope }
    }
}

impl Guard {
    /// Account and model-management actions exist only in the routed model dialog.
    pub(super) const MAIN_MODEL: Self = Self { kind: Some(Kind::Model), scope: None };

    /// Checks that `pk` still has the overlay that supplied this callback.
    pub(super) fn current(&self, pk: &Pickers) -> bool {
        self.kind.is_some() && self.kind == pk.open() && self.scope.as_deref() == pk.embedded_scope()
    }

    /// Returns an editor accessor for the search field. Rune can still deliver a
    /// focus change from the old field after a different composer has opened a menu.
    pub(super) fn search<S: PickerHost>(self) -> impl Fn(&mut S) -> Option<&mut TextEdit> + 'static {
        move |s| {
            if !self.current(s.pickers()) { return None; }
            Some(&mut s.pickers_mut().search)
        }
    }

    /// Runs `action` with the live host and input transaction only for this menu.
    pub(super) fn press<S: PickerHost>(
        self,
        action: impl Fn(&mut S, &mut Tx) + 'static,
    ) -> impl Fn(&mut S, &mut Tx) + 'static {
        move |s, tx| {
            if self.current(s.pickers()) {
                action(s, tx);
            }
        }
    }

    /// Dispatches the focused menu's key to its host. `search` enables window
    /// shortcuts for the routed model dialog only; embedded searches edit locally.
    pub(super) fn keys<S: PickerHost>(self, search: bool) -> impl Fn(&mut S, &KeyEvent, &mut Tx) -> bool + 'static {
        move |s, ev, tx| {
            !self.current(s.pickers())
                || s.picker_key(ev, tx)
                || (search && self.scope.is_none() && s.picker_search_key(ev, tx))
        }
    }
}
