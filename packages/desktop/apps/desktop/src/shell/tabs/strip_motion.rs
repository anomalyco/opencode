//! A tab that leaves or comes back with its page moves after the page does. Opening a page
//! lands at once (`jump::settle` keeps the reader's place) and lands every motion running in
//! that frame, the strip's too, so a tab would be gone or back in one frame. So the page changes
//! first and the strip a moment later, on its own springs. Archive and active sidebar tab close:
//! the page moves off the tab, then the tab fades and its slot closes, the tabs below gliding up
//! (`Transition::hold_layout`). Undo / ⇧⌘T reopen: the tab's page opens with the tab held out of
//! the strip, then its slot opens and it fades in. Under Reduce Motion the tab changes instantly.

use std::cell::Cell;

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use rune::{AnimExt as _, Spring, Tx};

use crate::App;
use crate::archive_trail::TabWas;
use crate::pickers::PickerHost as _;
use crate::tabs::{ClosedGroup, ClosedTab, Tab};

#[derive(Clone)]
struct PendingClose {
    uid: String,
    archived_only: bool,
}

/// The strip's half of a change whose page went first.
#[derive(Default)]
pub struct Pending {
    /// Tabs to close, their pages already left.
    close: Vec<PendingClose>,
    /// Tabs back in the list whose pages opened, kept out of the strip until they move in.
    coming: Vec<String>,
    /// When the page changed (updated untracked while waiting on a held page).
    at: Cell<f64>,
}

pub static STRIP_MOTION: Slot<Pending> = Slot::new();

/// How long the strip waits on the page: past the frames its opening settles in.
const AFTER_PAGE: f64 = 0.05;
/// Archive: the tab's slot closes once its fade is under way.
const FADE_FIRST: f32 = 0.08;
/// Crisp zero-bounce glide for interactive sidebar tab close and ⇧⌘T reopen.
const TAB_GLIDE: Spring = Spring::new(0.22, 0.0);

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

fn queue_close(s: &mut App, uid: &str, archived_only: bool, tx: &mut Tx) {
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
    later(s, tx).close.push(PendingClose { uid: uid.to_owned(), archived_only });
}

/// Closes archived session's tab `uid`: its page goes now, the tab a moment later. A tab still
/// waiting to come in isn't shown in any strip yet, so it closes immediately without flashing in.
pub(crate) fn close(s: &mut App, uid: &str, tx: &mut Tx) {
    queue_close(s, uid, true, tx);
}

/// Closes active sidebar tab `uid` interactively: switches the page first, then collapses the tab
/// slot smoothly once the page switch has settled.
pub(crate) fn close_user_tab(s: &mut App, uid: &str, tx: &mut Tx) {
    queue_close(s, uid, false, tx);
}

/// Holds reopened tab `uid` out of the strip until its page settles, then glides it in.
pub(crate) fn mark_coming(s: &mut App, uid: &str, tx: &mut Tx) {
    if s.kernel.slots.untracked(&STRIP_MOTION).coming.iter().any(|u| u == uid) {
        return;
    }
    later(s, tx).coming.push(uid.to_owned());
}

/// If ⇧⌘T is pressed before a pending interactive tab close finishes leaving the strip, cancels
/// that pending close and focuses the tab back immediately.
pub(crate) fn cancel_closing_tab(s: &mut App, tx: &mut Tx) -> bool {
    if !s.kernel.slots.untracked(&STRIP_MOTION).close.iter().any(|c| !c.archived_only) {
        return false;
    }
    let uid = {
        let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
        let Some(pos) = pending.close.iter().rposition(|c| !c.archived_only) else {
            return false;
        };
        pending.close.remove(pos).uid
    };
    s.select_tab(&uid, tx);
    true
}

/// Drops any pending interactive (`!archived_only`) close for `uid` when the user re-selects or
/// re-opens the tab before its 50 ms page-settle window elapses.
pub(crate) fn cancel_user_close(s: &mut App, uid: &str) {
    if s.kernel.slots.untracked(&STRIP_MOTION).close.iter().any(|c| !c.archived_only && c.uid == uid) {
        s.kernel.slots.get_mut(&STRIP_MOTION).close.retain(|c| c.archived_only || c.uid != uid);
    }
}

/// Strips tabs waiting to close from `order` so ⌘1–9 and adjacent tab stepping skip them during
/// the 50 ms page-settle window.
pub(crate) fn without_closing(s: &App, mut order: Vec<String>) -> Vec<String> {
    let close = &s.kernel.slots.get(&STRIP_MOTION).close;
    if !close.is_empty() {
        order.retain(|u| !close.iter().any(|c| c.uid == *u));
    }
    order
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
        s.kernel.slots.get_mut(&STRIP_MOTION).close.retain(|c| c.uid != uid);
        if was == TabWas::Shown {
            s.select_tab(&uid, tx);
        }
        return;
    }
    if was == TabWas::Shown && s.tab_layout() == crate::layout_state::TabLayout::Inbox {
        return open_page(s, server, id, tx);
    }
    match s.put_back_closed(server, id) {
        Some(uid) => {
            if s.animate_sidebar_tabs() {
                mark_coming(s, &uid, tx);
            }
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
    s.kernel.slots.get(&STRIP_MOTION).close.iter().any(|c| c.uid == uid)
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
    let mut moved = coming.iter().any(|uid| !close.iter().any(|c| c.uid == *uid));
    let mut settled = false;
    let mut saw_archive_close = false;
    let mut saw_user_close = false;
    // Tabs behind the page first, so a shown one's successor is none of them.
    let current = s.current_tab();
    let (shown, behind): (Vec<PendingClose>, Vec<PendingClose>) =
        close.into_iter().partition(|c| Some(&c.uid) == current.as_ref());
    for entry in behind.into_iter().chain(shown) {
        let Some((server, id)) = s.tabs.iter().find(|t| t.uid() == entry.uid).map(|t| (t.server.clone(), t.id.clone())) else {
            continue;
        };
        let was_shown = s.current_tab().as_deref() == Some(entry.uid.as_str());
        if entry.archived_only {
            // Its archive refused and put back meanwhile, on whichever server it lives: it stays.
            let kept = crate::servers::runtime::with_server(s, &server, |s| s.session(&id).is_some_and(|i| !i.is_archived())).unwrap_or(false);
            if kept {
                continue;
            }
            saw_archive_close = true;
        } else {
            // Re-focused meanwhile during the 50 ms settle window: keep the tab open.
            if was_shown {
                continue;
            }
            saw_user_close = true;
        }
        // Shown again meanwhile, it closes as a tab does: its page changes and lands at once.
        settled |= was_shown;
        moved |= !was_shown && !coming.contains(&entry.uid);
        s.close_tab(&entry.uid, tx);
    }
    if moved && !settled {
        if *s.appearance_state.reduced_motion {
            tx.instant();
        } else {
            tx.animated();
            if coming.is_empty() && saw_archive_close && !saw_user_close {
                tx.motion_curve(rune::tok::motion::GLIDE.delay(FADE_FIRST));
            } else {
                tx.motion_curve(TAB_GLIDE);
            }
        }
    }
    true
}

impl App {
    /// Whether a strip lists `tab`: on a shown server, and not still waiting to come in.
    pub(crate) fn tab_in_strip(&self, tab: &Tab) -> bool {
        self.tab_visible(tab) && !coming(self, tab)
    }

    /// Whether vertical sidebar tabs should smoothly animate on interactive close and ⇧⌘T reopen.
    pub(crate) fn animate_sidebar_tabs(&self) -> bool {
        self.tab_layout() == crate::layout_state::TabLayout::Vertical
            && !self.narrow()
            && !*self.appearance_state.reduced_motion
    }

    /// Closes tab `key` interactively: when closing the active tab in a vertical sidebar with
    /// motion enabled, switches pages first and smoothly collapses the tab row once settled;
    /// inactive sidebar tabs animate out on this frame.
    pub fn close_tab_animated(&mut self, key: &str, tx: &mut Tx) {
        let Some(uid) = self.tab(key).map(Tab::uid) else { return };
        let shown = self.current_tab().as_deref() == Some(uid.as_str());
        if shown && self.animate_sidebar_tabs() {
            close_user_tab(self, &uid, tx);
        } else {
            self.close_tab(key, tx);
        }
    }

    /// Captures a tab's active sidebar section or manual tab group before it closes, matching
    /// `App::nav_surface` precedence (`TabGroups` over `Sections`).
    pub(crate) fn closed_tab_group(&self, tab: &Tab) -> Option<ClosedGroup> {
        use crate::tabs::actions::NavSurface;
        match self.nav_surface() {
            NavSurface::TabGroups => crate::tabs::groups::closed_membership(self, tab),
            NavSurface::Sections | NavSurface::ConsolidatedSections => {
                crate::tabs::sections::closed_membership(self, &tab.uid())
            }
            _ => None,
        }
    }

    /// Updates enabled sidebar sections / manual tab groups immediately after `tab` is removed;
    /// allocates nothing and dirties neither slot when both experiments are off.
    pub(crate) fn notify_tab_closed_groups(&mut self, tab: &Tab) {
        if self.settings.sidebar_sections() {
            crate::tabs::sections::on_tab_closed(self, tab);
        }
        if self.settings.tab_groups() {
            crate::tabs::groups::on_tab_closed(self, tab);
        }
    }

    /// Insertion index in `self.tabs` when reopening `entry` onto the active grouping surface.
    pub(crate) fn reopen_insert_index(&self, entry: &ClosedTab, append: bool) -> usize {
        use crate::tabs::actions::NavSurface;
        if append {
            return self.tabs.len();
        }
        match (self.nav_surface(), &entry.group) {
            (NavSurface::TabGroups, Some(ClosedGroup::ManualGroup { id, member_index, .. })) => {
                crate::tabs::groups::reopen_tab_index(self, id, *member_index, entry.index)
            }
            (
                NavSurface::Sections | NavSurface::ConsolidatedSections,
                Some(ClosedGroup::Section { id, member_index, .. }),
            ) => crate::tabs::sections::reopen_tab_index(self, id, *member_index, entry.index),
            _ => entry.index.min(self.tabs.len()),
        }
    }

    /// Restores a reopened tab's sidebar section or manual tab group membership when that grouping
    /// surface is currently active.
    pub(crate) fn restore_closed_tab_group(&mut self, tab: &Tab, group: Option<&ClosedGroup>, activate: bool) {
        use crate::tabs::actions::NavSurface;
        match (self.nav_surface(), group) {
            (NavSurface::TabGroups, Some(ClosedGroup::ManualGroup { id, name, color, member_index })) => {
                crate::tabs::groups::restore_closed(self, tab, id, name, color, *member_index, activate);
            }
            (
                NavSurface::Sections | NavSurface::ConsolidatedSections,
                Some(ClosedGroup::Section { id, name, member_index, collapsed }),
            ) => {
                crate::tabs::sections::restore_closed(self, &tab.uid(), id, name, *member_index, *collapsed, activate);
            }
            _ => {}
        }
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