//! The Sidebar sorted by Manual has no pins: its list is already picked, ordered, grouped and
//! sectioned by hand, so a pinned session is an ordinary tab there (`pins::apart`). Pins stay
//! saved, and Recent and Tabs show them as before.
//!
//! So nothing pinned disappears, entering Manual (switching to it, or launching in it) takes in
//! each visible pin it hasn't yet: at the top of the list in pin order, where the pinned area drew
//! it, opened as a tab if it wasn't one. Only the edge does this, never every frame, and the pins
//! Manual has taken in are remembered per window, beside its tabs (`"navigation.manualPins"`):
//! one closed or moved in Manual stays so when Manual is entered again, and only pins made since
//! (in Recent or Tabs) come in. Every window's pinned area drew every pin, so each window takes
//! them in on its own.

use opencode_kernel::Slot;
use rune::Tx;

use super::{PinRef, ref_visible, state};
use crate::App;
use crate::tabs::Tab;

const KEY: &str = "navigation.manualPins";

/// Whether the window showed the Sidebar sorted by Manual when last polled.
#[derive(Default, PartialEq, Eq)]
enum Shown {
    #[default]
    Elsewhere,
    Manual,
}

enum Effect {
    None,
    TakeIn,
}

impl Shown {
    fn step(&mut self, manual: bool) -> Effect {
        let next = if manual { Self::Manual } else { Self::Elsewhere };
        let entered = *self == Self::Elsewhere && next == Self::Manual;
        *self = next;
        if entered { Effect::TakeIn } else { Effect::None }
    }
}

static SHOWN: Slot<Shown> = Slot::new_untracked_mut();

/// Scheduled with the sections' poll (`tabs::sections`).
pub(crate) fn poll(s: &mut App, _now: f64, _tx: &mut Tx) -> bool {
    // A launch still waiting on its server may yet replace the tabs: enter once they're settled.
    if crate::launch::waiting(s) {
        return false;
    }
    let manual = !s.window.is_settings() && s.settings.new_navigation.manual_list();
    match s.kernel.slots.get_or_default_mut_untracked(&SHOWN).step(manual) {
        Effect::None => false,
        Effect::TakeIn => take_in(s),
    }
}

/// Puts the visible pins Manual hasn't taken in at the top in pin order, opening a tab for each
/// that isn't one, then remembers every visible pin as taken in. Whether the tabs changed.
fn take_in(s: &mut App) -> bool {
    let saved: Vec<String> = if s.persists() {
        crate::storage::json(&opencode_storage::window_namespace(&s.window.id), KEY)
            .and_then(|v| v.as_array().map(|a| a.iter().filter_map(|k| k.as_str().map(str::to_owned)).collect()))
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    let refs: Vec<PinRef> = state(s).doc.refs().cloned().collect();
    let mut taken: Vec<String> = Vec::with_capacity(refs.len());
    let mut head: Vec<Tab> = Vec::new();
    for r in &refs {
        let key = r.key();
        let visible = ref_visible(s, r);
        if visible && !saved.contains(&key) {
            let at = s.tabs.iter().position(|t| !t.is_draft() && t.is(&r.server, &r.session_id));
            head.push(match at {
                Some(i) => s.tabs.remove(i),
                None => tab_for(s, r),
            });
        }
        if visible || saved.contains(&key) {
            taken.push(key);
        }
    }
    if taken != saved && s.persists() {
        crate::windows::store::save(&s.window, KEY, &serde_json::json!(taken));
    }
    if head.is_empty() {
        return false;
    }
    s.tabs.splice(0..0, head);
    s.save_tabs();
    true
}

/// A tab for pinned session `r`, titled as the pinned area titled it.
fn tab_for(s: &App, r: &PinRef) -> Tab {
    let info = (r.server == *crate::servers::runtime::active(s)).then(|| s.session_untracked(&r.session_id)).flatten();
    let closed = s.gestures.closed.entries().find(|c| c.tab.is(&r.server, &r.session_id));
    let (title, directory) = match (info, closed) {
        (Some(i), _) => (i.title.to_string(), i.directory.to_string()),
        (None, Some(c)) => (c.tab.title.clone(), c.tab.directory.clone()),
        (None, None) => (String::new(), String::new()),
    };
    Tab::session_on(r.session_id.clone(), r.server.clone(), title, directory)
}
