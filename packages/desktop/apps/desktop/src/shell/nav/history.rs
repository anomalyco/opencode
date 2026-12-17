//! ⌘[ and ⌘] go back and forward through where you've been: Desktop's titlebar history
//! (`shell/titlebar/history.ts`). Every move to another page is an entry (a session, a subagent,
//! a new draft, Settings); a new move drops what was ahead. Back and forward open the
//! entry at once, with no animation. Closing a tab or deleting a session drops its entries.
//! Settings is one entry whose page follows the page shown (Desktop navigates between its pages
//! with `replace`), so going back into Settings reopens the page it was left on.

use crate::pickers::PickerHost as _;
use rune::{KeyEvent, MenuItem, Tx};

use crate::keymap::Bind;
use crate::settings::pages::Page;
use crate::{App, Route};

const MAX: usize = 100;

/// One entry: the page, and the Settings page over it, if any.
#[derive(Clone, Debug, PartialEq)]
pub struct Place {
    pub route: Route,
    pub settings: Option<Page>,
}

impl Place {
    /// The same entry, whichever Settings page it shows.
    fn same(&self, other: &Place) -> bool {
        self.settings.is_some() && other.settings.is_some() || (self.route == other.route && self.settings == other.settings)
    }

    fn is_landing(&self) -> bool {
        self.route == Route::Landing && self.settings.is_none()
    }
}

#[derive(Default)]
pub struct History {
    stack: Vec<Place>,
    cursor: Cursor,
}

/// `shell/titlebar/history-machine.ts` at e85035a36c. While traversing, repeated
/// Back/Forward steps from the target; a failed navigation stays at the source.
enum Cursor { Idle(usize), Traversing { source: usize, target: usize } }

impl Default for Cursor { fn default() -> Self { Self::Idle(0) } }

enum Event { Location(Place), Back(Option<Place>), Forward }

impl History {
    /// Approximate heap bytes owned by the navigation history stack, deduplicating shared
    /// `ServerKey` strings against `seen_bytes`.
    #[cfg(feature = "perf-monitor")]
    pub(crate) fn estimated_bytes(&self, seen_bytes: &mut std::collections::HashSet<usize>) -> usize {
        let mut total = self.stack.capacity().saturating_mul(size_of::<Place>());
        for place in &self.stack {
            match &place.route {
                Route::Session { id, server } => {
                    total = total.saturating_add(id.capacity());
                    if !server.0.is_empty()
                        && seen_bytes.insert(std::sync::Arc::as_ptr(&server.0).cast::<()>().addr())
                    {
                        total = total.saturating_add(server.0.len());
                    }
                }
                Route::Draft(id) => total = total.saturating_add(id.capacity()),
                Route::Landing | Route::Home | Route::Automations => {}
            }
        }
        total
    }

    pub fn places(&self) -> Vec<Place> {
        self.stack.clone()
    }

    pub fn index(&self) -> usize {
        match self.cursor { Cursor::Idle(i) => i, Cursor::Traversing { target, .. } => target }
    }

    /// Whether `observe` would leave the history as it is: the app is where the current entry says.
    fn holds(&self, route: &Route, settings: &Option<Page>) -> bool {
        matches!(self.cursor, Cursor::Idle(i) if self.stack.get(i).is_some_and(|cur| cur.route == *route && cur.settings == *settings))
    }

    /// Whether `Route::Landing` with Settings closed must still be observed (leaving a Settings
    /// entry or settling a traversal to Landing or away from Settings).
    fn tracks_landing(&self) -> bool {
        if self.stack.get(self.index()).is_some_and(|p| p.settings.is_some()) {
            return true;
        }
        matches!(
            self.cursor,
            Cursor::Traversing { source, target }
                if self.stack.get(target).is_some_and(Place::is_landing)
                    || self.stack.get(source).is_some_and(|p| p.settings.is_some())
        )
    }

    /// Where the app is now.
    fn observe(&mut self, now: Place) {
        if let Cursor::Traversing { source, target } = self.cursor {
            let resolved = if self.stack.get(target).is_some_and(|p| p.same(&now)) { target } else { source };
            self.cursor = Cursor::Idle(resolved.min(self.stack.len().saturating_sub(1)));
        }
        if self.stack.is_empty() {
            if !now.is_landing() {
                self.stack.push(now);
            }
            self.cursor = Cursor::Idle(0);
            return;
        }
        let index = self.index().min(self.stack.len() - 1);
        if self.stack[index].same(&now) {
            self.stack[index] = now;
            return;
        }
        if now.is_landing() {
            // Landing on the empty window without settling a traversal to a stored Landing
            // entry never records Landing; when leaving Settings over Landing, drop it and any
            // trailing Landing placeholder.
            if self.stack[index].settings.is_some() && self.stack[index].route == Route::Landing {
                self.stack.truncate(index);
                while self.stack.last().is_some_and(Place::is_landing) {
                    self.stack.pop();
                }
                self.cursor = Cursor::Idle(self.stack.len().saturating_sub(1));
            }
            return;
        }
        self.stack.truncate(index + 1);
        while self.stack.last().is_some_and(Place::is_landing) {
            self.stack.pop();
        }
        self.stack.push(now);
        if self.stack.len() > MAX {
            self.stack.remove(0);
        }
        self.cursor = Cursor::Idle(self.stack.len() - 1);
    }

    fn step(&mut self, event: Event) -> Option<Place> {
        let mut source = match self.cursor { Cursor::Idle(i) | Cursor::Traversing { source: i, .. } => i };
        let target = match event {
            Event::Location(now) => { self.observe(now); return None; }
            Event::Forward => self.index() + 1,
            Event::Back(None) => self.index().checked_sub(1)?,
            Event::Back(Some(to)) if self.stack.is_empty() => {
                self.stack.push(to);
                self.cursor = Cursor::Traversing { source: 0, target: 0 };
                return self.stack.first().cloned();
            }
            Event::Back(Some(to)) => match self.index().checked_sub(1) {
                Some(i) => { self.stack[i] = to; i }
                None => { self.stack.insert(0, to); source += 1; 0 }
            },
        };
        let to = self.stack.get(target)?.clone();
        self.cursor = Cursor::Traversing { source, target };
        Some(to)
    }

    /// Drops the entries `gone` picks, and the repeats that leaves side by side.
    pub fn forget(&mut self, gone: impl Fn(&Place) -> bool) {
        let mut kept: Vec<Place> = Vec::new();
        let mut index = 0;
        for (i, place) in std::mem::take(&mut self.stack).into_iter().enumerate() {
            if gone(&place) {
                continue;
            }
            if !kept.last().is_some_and(|k| k.same(&place)) {
                kept.push(place);
            }
            if i <= self.index() {
                index = kept.len() - 1;
            }
        }
        self.stack = kept;
        self.cursor = Cursor::Idle(index);
    }
}

/// `forward` for ⌘], `false` for ⌘[. Desktop reads `{` and `}` as the brackets, and a layout
/// that types no ASCII there falls back to the physical key via `Bind::matches_tx`
/// (`packages/app/src/shell/commands/keymap.ts`, `opencode#66179`).
pub fn bracket(ev: &KeyEvent, tx: &Tx) -> Option<bool> {
    // Desktop's mod+[ has no Shift, and ⇧⌘[ is the side panel's previous tab: the keybind's
    // match lets Shift through on punctuation, so Back must say no to it itself.
    if ev.mods.shift {
        return None;
    }
    [(Bind::GoBack, false), (Bind::GoForward, true)]
        .into_iter()
        .find(|(b, _)| b.matches_tx(ev, tx))
        .map(|(_, forward)| forward)
}

impl App {
    /// Notes where the app is, so a move made since the last look joins the history.
    pub fn sync_history(&mut self) {
        if *self.route == Route::Landing && !self.settings_open() && !self.nav.tracks_landing() {
            return;
        }
        let page = self.settings_open().then(|| self.kernel.slots.get(&crate::settings::SETTINGS_PAGES).page.clone());
        // Every poll comes here: the history is written only when the app moved.
        if !self.nav.holds(&self.route, &page) && (self.opening.is_none() || matches!(self.nav.cursor, Cursor::Idle(_))) {
            let now = Place { route: (*self.route).clone(), settings: page };
            self.nav.step(Event::Location(now));
        }
    }

    /// Opens the entry before (or after) this one. False when there's nowhere to go.
    pub fn navigate(&mut self, forward: bool, tx: &mut Tx) -> bool {
        self.sync_history();
        let dest = if !forward && self.settings_open() {
            (self.nav.index() == 0 && *self.route == Route::Landing)
                .then_some(Place { route: Route::Landing, settings: None })
        } else {
            None
        };
        let Some(to) = self.nav.step(if forward { Event::Forward } else { Event::Back(dest) }) else { return false };
        tx.instant();
        self.cancel_open(tx);
        self.close_picker(false);
        match to.route {
            Route::Session { id, server } => {
                crate::servers::runtime::switch(self, &server);
                self.open(&id, tx);
            }
            Route::Home if !self.uses_home_browser() => {
                *self.route = Route::Landing;
                crate::surfaces::split::on_navigation(self);
                let _ = self.resolve_landing(tx);
            }
            route => { *self.route = route; crate::surfaces::split::on_navigation(self); }
        }
        match (to.settings, self.settings_open()) {
            (Some(page), _) => {
                tx.scroll_to_instant("settings", 0.0, 0.0);
                self.open_settings_at(page);
            }
            (None, true) => self.close_settings(),
            (None, false) => {}
        }
        session_view::jump::settle(self, tx);
        true
    }

    /// Removes explicit Home entries from Back/Forward history (when Session browser switches to Search).
    pub(crate) fn forget_home_history(&mut self) {
        self.nav.forget(|p| p.route == Route::Home);
    }

    /// A tab is closed or sessions are deleted: their pages on the active server leave the history.
    pub fn forget_history(&mut self, gone: impl Fn(&App, &str) -> bool) {
        self.sync_history();
        let active = crate::servers::runtime::active(self).clone();
        let ids: Vec<String> = self
            .nav
            .stack
            .iter()
            .filter_map(|p| match &p.route {
                Route::Session { id, server } if *server == active && gone(self, id) => Some(id.clone()),
                _ => None,
            })
            .collect();
        self.nav.forget(|p| matches!(&p.route, Route::Session { id, server } if *server == active && ids.contains(id)));
    }
}

/// The Go menu's Back and Forward (`keys_first`, so focused fields, modals and `on_key` see
/// ⌘[ and ⌘] before the menu item).
pub fn menu_items() -> Vec<MenuItem<App>> {
    use crate::menubar::keyed;
    vec![
        keyed(MenuItem::new(opencode_i18n::t!("desktop.menu.back"), |s: &mut App, tx: &mut Tx| {
            s.navigate(false, tx);
        }).id("Go/Back").menu("Go"), Bind::GoBack)
        .keys_first(),
        keyed(MenuItem::new(opencode_i18n::t!("desktop.menu.forward"), |s: &mut App, tx: &mut Tx| {
            s.navigate(true, tx);
        }).id("Go/Forward").menu("Go"), Bind::GoForward)
        .keys_first(),
    ]
}
