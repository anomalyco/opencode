//! A tab that leaves or comes back with its page moves after the page does. Opening a page
//! lands at once (`jump::settle` keeps the reader's place) and lands every motion running in
//! that frame, the strip's too, so a tab would be gone or back in one frame. So the page changes
//! first and the strip a moment later, on its own springs. Archive: the page moves off the tab,
//! then the tab fades and its slot closes, the tabs below gliding up (Rune's strip gives every
//! tab `Transition::hold_layout`). Undo: the tab's page opens with the tab held out of the
//! strip, then its slot opens and it fades in. Under Reduce Motion the tab only fades.

use std::cell::Cell;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use rune::{AnimExt as _, Tx};

use crate::App;
use crate::archive_trail::TabWas;
use crate::pickers::PickerHost as _;
use crate::tabs::Tab;

/// The strip's half of a change whose page went first.
#[derive(Default)]
pub struct Pending {
    /// Tabs to close, their pages already left.
    close: Vec<String>,
    /// Tabs back in the list whose pages opened, kept out of the strip until they move in.
    coming: Vec<String>,
    /// When the page changed (updated untracked while waiting on a held page).
    at: Cell<f64>,
}

pub static STRIP_MOTION: Slot<Pending> = Slot::new();

/// How long the strip waits on the page: past the frames its opening settles in.
const AFTER_PAGE: f64 = 0.05;
/// The tab's slot closes once its fade is under way.
const FADE_FIRST: f32 = 0.08;

pub struct StripMotionFeature;

impl Feature<App> for StripMotionFeature {
    fn id(&self) -> &'static str {
        "feature.strip-motion"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&STRIP_MOTION);
        builder.schedule(crate::tick::stage::REACT_SHELL, "strip-motion.poll", |s, _, tx| poll(s, tx));
    }
}

/// Closes archived session's tab `uid`: its page goes now, the tab a moment later. A tab still
/// waiting to come in isn't shown in any strip yet, so it closes immediately without flashing in.
pub(crate) fn close(s: &mut App, uid: &str, tx: &mut Tx) {
    if closing_uid(s, uid) {
        return;
    }
    let was_coming = {
        let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
        let before = pending.coming.len();
        pending.coming.retain(|u| u != uid);
        pending.coming.len() < before
    };
    if was_coming {
        s.close_tab(uid, tx);
        return;
    }
    if s.current_tab().as_deref() == Some(uid) {
        match s.next_tab_after_closing(uid) {
            Some(next) => s.select_tab(&next, tx),
            None => {
                s.close_picker(false);
                s.go_home(tx);
                tx.blur();
            }
        }
    }
    later(s, tx).close.push(uid.to_owned());
}

/// Shows session `id` on `server` again as it showed before its archive (`was`), as Undo and
/// a refused archive do: the page now, its tab a moment later. A tab whose close is still
/// waiting just stays; under the Inbox layout, or with no closed tab to put back, its page opens
/// as its row would.
pub(crate) fn restore(s: &mut App, server: &ServerKey, id: &str, was: TabWas, tx: &mut Tx) {
    if was == TabWas::Absent {
        return;
    }
    let uid = crate::tabs::session_uid(server, id);
    if closing_uid(s, &uid) {
        s.kernel.slots.get_mut(&STRIP_MOTION).close.retain(|u| *u != uid);
        if was == TabWas::Shown {
            s.select_tab(&uid, tx);
        }
        return;
    }
    if was == TabWas::Shown && s.tab_layout() == crate::layout_state::TabLayout::Inbox {
        return open_page(s, server, id, tx);
    }
    match s.put_back_closed(id) {
        Some(uid) => {
            later(s, tx).coming.push(uid.clone());
            if was == TabWas::Shown {
                s.select_tab(&uid, tx);
            }
        }
        None if was == TabWas::Shown => open_page(s, server, id, tx),
        None => {}
    }
}

fn open_page(s: &mut App, server: &ServerKey, id: &str, tx: &mut Tx) {
    crate::servers::runtime::switch(s, server);
    s.open(id, tx);
}

/// Whether `tab` is back in the list but not yet in the strip.
pub(crate) fn coming(s: &App, tab: &Tab) -> bool {
    let pending = s.kernel.slots.get(&STRIP_MOTION);
    !pending.coming.is_empty() && pending.coming.contains(&tab.uid())
}

/// Whether `tab` is waiting to close: still in the list, but no longer a tab to go to.
pub(crate) fn closing(s: &App, tab: &Tab) -> bool {
    closing_uid(s, &tab.uid())
}

pub(crate) fn closing_uid(s: &App, uid: &str) -> bool {
    s.kernel.slots.get(&STRIP_MOTION).close.iter().any(|u| u == uid)
}

fn later<'a>(s: &'a mut App, tx: &mut Tx) -> &'a mut Pending {
    let now = *s.clock;
    tx.wake_after(std::time::Duration::from_secs_f64(AFTER_PAGE));
    let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
    pending.at.set(now);
    pending
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let pending = s.kernel.slots.untracked(&STRIP_MOTION);
    if pending.close.is_empty() && pending.coming.is_empty() {
        return false;
    }
    // A page held while its messages load lands with a settle: the strip waits past it.
    if s.opening.as_ref().is_some_and(|o| !o.loading()) {
        pending.at.set(*s.clock);
        tx.wake_after(std::time::Duration::from_secs_f64(AFTER_PAGE));
        return false;
    }
    let wait = pending.at.get() + AFTER_PAGE - *s.clock;
    if wait > 0.0 {
        tx.wake_after(std::time::Duration::from_secs_f64(wait));
        return false;
    }
    let Pending { close, coming, .. } = std::mem::take(s.kernel.slots.get_mut(&STRIP_MOTION));
    let mut moved = coming.iter().any(|uid| !close.contains(uid));
    let mut settled = false;
    // Tabs behind the page first, so a shown one's successor is none of them.
    let current = s.current_tab();
    let (shown, behind): (Vec<String>, Vec<String>) = close.into_iter().partition(|uid| Some(uid) == current.as_ref());
    for uid in behind.into_iter().chain(shown) {
        let Some((server, id)) = s.tabs.iter().find(|t| t.uid() == uid).map(|t| (t.server.clone(), t.id.clone())) else {
            continue;
        };
        // Its archive refused and put back meanwhile, on whichever server it lives: it stays.
        let kept = crate::servers::runtime::with_server(s, &server, |s| s.session(&id).is_some_and(|i| i.archived.is_none())).unwrap_or(false);
        if kept {
            continue;
        }
        // Shown again meanwhile, it closes as a tab does: its page changes and lands at once.
        let was_shown = s.current_tab().as_deref() == Some(uid.as_str());
        settled |= was_shown;
        moved |= !was_shown && !coming.contains(&uid);
        s.close_tab(&uid, tx);
    }
    // `close_tab` lands at once, as a tab closed with its ✕ goes; these move, unless a page
    // changed with them. A tab coming in has its slot open at once, under its fade.
    if moved && !settled {
        tx.animated();
        let delay = if coming.is_empty() { FADE_FIRST } else { 0.0 };
        tx.motion_curve(rune::tok::motion::GLIDE.delay(delay));
    }
    true
}

impl App {
    /// Whether a strip lists `tab`: on a shown server, and not still waiting to come in.
    pub(crate) fn tab_in_strip(&self, tab: &Tab) -> bool {
        self.tab_visible(tab) && !coming(self, tab)
    }

    /// The tab to show when `uid` closes: the next in its group or section, else the next
    /// shown one after it, else before it. Never one waiting to close.
    pub(crate) fn next_tab_after_closing(&self, uid: &str) -> Option<String> {
        let i = self.tab_at(uid)?;
        crate::tabs::groups::next_visible_after_closing(self, uid)
            .or_else(|| crate::tabs::sections::next_visible_after_closing(self, uid))
            .or_else(|| {
                let shown = |t: &&Tab| self.tab_visible(t) && !closing(self, t);
                self.tabs[i + 1..].iter().find(shown).or_else(|| self.tabs[..i].iter().rev().find(shown)).map(Tab::uid)
            })
    }
}
