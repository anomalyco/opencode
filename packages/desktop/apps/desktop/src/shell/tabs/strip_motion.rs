//! A tab that leaves or comes back with its page moves after the page does. Opening a page
//! lands at once (`jump::settle` keeps the reader's place) and lands every motion running in
//! that frame, the strip's too, so a tab would be gone or back in one frame. So the page changes
//! first and the strip a moment later, on its own springs. Archive and active sidebar tab close:
//! the page moves off the tab, then the tab fades and its slot closes, the tabs below gliding up
//! (`Transition::hold_layout`). Undo / ⇧⌘T reopen: the tab's page opens with the tab held out of
//! the strip, then its slot opens and it fades in. Under Reduce Motion the tab changes instantly.

use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::servers::ServerKey;
use rune::{AnimExt as _, Spring, Tx, WakeKey};

use crate::App;
use crate::archive_trail::TabWas;
use crate::pickers::PickerHost as _;
use crate::tabs::{ClosedTab, Tab};

#[derive(Clone)]
struct PendingClose {
    uid: String,
    archived_only: bool,
}

/// Per-instance even `WakeKey` allocator (`0x0700_0100_...`, step `+2`) for strip-motion settles.
static NEXT_STRIP_MOTION_WAKE_KEY: AtomicU64 = AtomicU64::new(0x0700_0100_0000_0000);

/// The strip's half of a change whose page went first.
pub struct Pending {
    /// Tabs to close, their pages already left.
    close: Vec<PendingClose>,
    /// Tabs back in the list whose pages opened, kept out of the strip until they move in.
    coming: Vec<String>,
    /// When the page changed (updated untracked while waiting on a held page).
    at: Cell<f64>,
    wake_key: WakeKey,
    wake_armed: Cell<Option<f64>>,
}

impl Default for Pending {
    fn default() -> Self {
        Self {
            close: Vec::new(),
            coming: Vec::new(),
            at: Cell::new(0.0),
            wake_key: WakeKey::new(NEXT_STRIP_MOTION_WAKE_KEY.fetch_add(2, Ordering::Relaxed)),
            wake_armed: Cell::new(None),
        }
    }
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
    if s.kernel.slots.untracked(&STRIP_MOTION).coming.iter().any(|u| u == uid) {
        let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
        pending.coming.retain(|u| u != uid);
        cancel_if_empty(pending, tx);
        s.close_tab(uid, tx);
        return;
    }
    if s.current_tab().as_deref() == Some(uid) {
        match s.next_tab_after_closing(uid) {
            Some(next) => s.select_tab(&next, tx),
            None => {
                s.close_picker(false);
                s.open_home(tx);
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
        let uid = pending.close.remove(pos).uid;
        cancel_if_empty(pending, tx);
        uid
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
        let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
        pending.close.retain(|c| c.uid != uid);
        cancel_if_empty(pending, tx);
        if was == TabWas::Shown {
            s.select_tab(&uid, tx);
        }
        return;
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
    s.kernel.slots.get(&STRIP_MOTION).coming.iter().any(|u| tab.uid_eq(u))
}

/// Whether `tab` is waiting to close: still in the list, but no longer a tab to go to.
pub(crate) fn closing(s: &App, tab: &Tab) -> bool {
    closing_uid(s, tab.uid_str())
}

pub(crate) fn closing_uid(s: &App, uid: &str) -> bool {
    s.kernel.slots.get(&STRIP_MOTION).close.iter().any(|c| c.uid == uid)
}

fn arm_wake(pending: &Pending, due: f64, tx: &mut Tx) {
    if due.is_finite() {
        let clock = tx.clock();
        if clock.is_finite()
            && pending.wake_armed.get().is_some_and(|prev| prev.to_bits() == due.to_bits() && prev > clock)
        {
            return;
        }
        pending.wake_armed.set(Some(due));
        tx.wake_at_key(pending.wake_key, due);
    } else if pending.wake_armed.take().is_some() {
        tx.cancel_wake(pending.wake_key);
    }
}

fn cancel_if_empty(pending: &Pending, tx: &mut Tx) {
    if pending.close.is_empty() && pending.coming.is_empty() && pending.wake_armed.take().is_some() {
        tx.cancel_wake(pending.wake_key);
    }
}

fn later<'a>(s: &'a mut App, tx: &mut Tx) -> &'a mut Pending {
    let now = *s.clock;
    let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
    pending.at.set(now);
    arm_wake(pending, now + AFTER_PAGE, tx);
    pending
}

fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let pending = s.kernel.slots.untracked(&STRIP_MOTION);
    if pending.close.is_empty() && pending.coming.is_empty() {
        cancel_if_empty(pending, tx);
        return false;
    }
    // A page held while its messages load lands with a settle: the strip waits past it.
    if rune::Tracked::untracked(&s.opening).as_ref().is_some_and(|o| !o.loading()) {
        let now = *s.clock;
        pending.at.set(now);
        arm_wake(pending, now + AFTER_PAGE, tx);
        return false;
    }
    let due = pending.at.get() + AFTER_PAGE;
    if due > *s.clock {
        arm_wake(pending, due, tx);
        return false;
    }
    let (close, coming) = {
        let pending = s.kernel.slots.get_mut(&STRIP_MOTION);
        pending.at.set(0.0);
        if pending.wake_armed.take().is_some() {
            tx.cancel_wake(pending.wake_key);
        }
        (std::mem::take(&mut pending.close), std::mem::take(&mut pending.coming))
    };
    let drain = apply_pending_closes(s, close, &coming, tx);
    if drain.moved && !drain.settled {
        if *s.appearance_state.reduced_motion {
            tx.instant();
        } else {
            tx.animated();
            if coming.is_empty() && drain.saw_archive_close && !drain.saw_user_close {
                tx.motion_curve(rune::tok::motion::GLIDE.delay(FADE_FIRST));
            } else {
                tx.motion_curve(TAB_GLIDE);
            }
        }
    }
    true
}

struct CloseDrain {
    moved: bool,
    settled: bool,
    saw_archive_close: bool,
    saw_user_close: bool,
}

fn apply_pending_closes(s: &mut App, close: Vec<PendingClose>, coming: &[String], tx: &mut Tx) -> CloseDrain {
    let index_uids = !close.is_empty() && !coming.is_empty() && close.len() + coming.len() > 8;
    let moved = if index_uids {
        let close_uids: HashSet<&str> = close.iter().map(|c| c.uid.as_str()).collect();
        coming.iter().any(|uid| !close_uids.contains(uid.as_str()))
    } else {
        coming.iter().any(|uid| !close.iter().any(|c| c.uid == *uid))
    };
    let coming_uids: Option<HashSet<&str>> =
        (index_uids && !moved).then(|| coming.iter().map(String::as_str).collect());
    let mut drain = CloseDrain {
        moved,
        settled: false,
        saw_archive_close: false,
        saw_user_close: false,
    };
    // Tabs behind the page first, so a shown one's successor is none of them.
    let current = s.current_tab();
    let mut tab_index: Option<HashMap<String, (ServerKey, String)>> = (close.len() > 2 && s.tabs.len() > 8).then(|| {
        let mut wanted: HashSet<&str> = close.iter().map(|c| c.uid.as_str()).collect();
        let mut map = HashMap::with_capacity(wanted.len());
        for t in s.tabs.iter() {
            let uid = t.uid_str();
            if wanted.remove(uid) {
                map.insert(uid.to_owned(), (t.server.clone(), t.id.clone()));
                if wanted.is_empty() {
                    break;
                }
            }
        }
        map
    });
    let (shown, behind): (Vec<PendingClose>, Vec<PendingClose>) =
        close.into_iter().partition(|c| Some(&c.uid) == current.as_ref());
    for entry in behind.into_iter().chain(shown) {
        let target = match tab_index.as_ref() {
            Some(index) => index.get(&entry.uid).cloned(),
            None => s.tabs.iter().find(|t| t.uid_eq(&entry.uid)).map(|t| (t.server.clone(), t.id.clone())),
        };
        let Some((server, id)) = target else {
            continue;
        };
        let was_shown = s.current_tab().as_deref() == Some(entry.uid.as_str());
        if entry.archived_only {
            // Its archive refused and put back meanwhile, on whichever server it lives: it stays.
            let kept = crate::servers::runtime::with_server(s, &server, |s| s.session(&id).is_some_and(|i| !i.is_archived())).unwrap_or(false);
            if kept {
                continue;
            }
            drain.saw_archive_close = true;
        } else {
            // Re-focused meanwhile during the 50 ms settle window: keep the tab open.
            if was_shown {
                continue;
            }
            drain.saw_user_close = true;
        }
        // Shown again meanwhile, it closes as a tab does: its page changes and lands at once.
        drain.settled |= was_shown;
        if !drain.moved && !was_shown {
            let in_coming = coming_uids.as_ref().map_or_else(
                || coming.contains(&entry.uid),
                |set| set.contains(entry.uid.as_str()),
            );
            drain.moved = !in_coming;
        }
        if let Some(index) = tab_index.as_mut() {
            index.remove(&entry.uid);
        }
        s.close_tab(&entry.uid, tx);
    }
    drain
}

/// Synchronously finishes any tab closes waiting out the 50 ms page-settle window before
/// persisting restore state on close or quit, so an immediate exit does not resurrect them.
pub(crate) fn flush_pending_closes(s: &mut App) {
    if s.kernel.slots.try_untracked(&STRIP_MOTION).is_none_or(|p| p.close.is_empty()) {
        return;
    }
    let _ = s.show_draft();
    let close = std::mem::take(&mut s.kernel.slots.get_mut(&STRIP_MOTION).close);
    let mut tx = Tx::default();
    let drain = apply_pending_closes(s, close, &[], &mut tx);
    if (drain.saw_archive_close || drain.saw_user_close) && s.tabs.is_empty() {
        if !s.settings_open() && *s.route != crate::Route::Automations {
            s.open_home(&mut tx);
        } else {
            *s.gestures.home_open = true;
        }
    }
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

    /// Insertion index in `self.tabs` when reopening `entry`: among its section's open tabs.
    pub(crate) fn reopen_insert_index(&self, entry: &ClosedTab, append: bool) -> usize {
        if append {
            return self.tabs.len();
        }
        match &entry.group {
            Some(g) => crate::tabs::sections::reopen_tab_index(self, &g.id, g.member_index, entry.index),
            None => entry.index.min(self.tabs.len()),
        }
    }

    /// The tab to show when `uid` closes: the next in its section, else the next shown one after
    /// it, else before it. Never one waiting to close.
    pub(crate) fn next_tab_after_closing(&self, uid: &str) -> Option<String> {
        let i = self.tab_at(uid)?;
        crate::tabs::sections::next_visible_after_closing(self, uid).or_else(|| {
            let shown = |t: &&Tab| self.tab_visible(t) && !closing(self, t);
            self.tabs[i + 1..].iter().find(shown).or_else(|| self.tabs[..i].iter().rev().find(shown)).map(Tab::uid)
        })
    }
}