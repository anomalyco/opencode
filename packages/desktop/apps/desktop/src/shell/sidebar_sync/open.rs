//! Open sessions in the shared sidebar: the tabs of the app's first window, which Manual lists.
//! Any other window keeps tabs of its own, and drafts are only here. As with `hides`, comparing
//! the tabs with what they last were finds every edit, wherever in the app it was made.

use opencode_kernel::Slot;
use opencode_kit::servers::ServerKey;
use opencode_sidebar::OPEN;
use rune::{Tracked, Tx};

use super::lists::{merge, pairs, refs};
use super::{Shared, with_shared};
use crate::App;
use crate::servers::runtime;
use crate::tabs::pins::PinRef;
use crate::tabs::{Tab, sections, session_uid};

/// The window's tabs when they were last compared, for the window whose tabs sync.
#[derive(Default)]
pub(super) struct Known {
    tabs: Option<Vec<PinRef>>,
    /// The tabs' `Tracked::version` then. None while a session of theirs still starts.
    compared: Option<u64>,
    /// The version of the shared sidebar they show.
    shown: u64,
}

pub(super) static KNOWN: Slot<Known> = Slot::new();

/// Whether this is the window whose tabs sync. While the app quits, one that is still open
/// doesn't take over from the first.
fn syncs(s: &App) -> bool {
    !s.window.is_settings() && crate::windows::is_first(s) && !rune::quitting()
}

/// Whether the server doesn't have `tab`'s session yet. Another app would find it missing.
fn starting(s: &App, tab: &Tab) -> bool {
    Tracked::untracked(&s.queue.starts).has_for(&tab.server, &tab.id)
}

fn open(s: &App) -> Vec<PinRef> {
    let tabs = Tracked::untracked(&s.tabs).iter();
    tabs.filter(|tab| !tab.is_draft() && !starting(s, tab)).map(|tab| PinRef::new(tab.server.clone(), tab.id.as_str())).collect()
}

/// The servers the app lists. Removing one takes its tabs along, which closes them nowhere else.
fn listed() -> Vec<ServerKey> {
    runtime::listed().into_iter().map(|listed| listed.key).collect()
}

/// The window's tabs are up to date with the shared ones.
pub(super) fn settle(s: &mut App) {
    if s.kernel.slots.untracked(&KNOWN).tabs.is_none() {
        return;
    }
    let tabs = open(s);
    let all = Tracked::untracked(&s.tabs).iter().filter(|tab| !tab.is_draft()).count();
    let compared = (tabs.len() == all).then(|| Tracked::version(&s.tabs));
    let known = s.kernel.slots.get_mut(&KNOWN);
    known.tabs = Some(tabs);
    known.compared = compared;
}

/// Carries what was opened, closed or moved here since the last time to the shared sidebar. The
/// first time a server is followed, its sessions open here that the shared sidebar knows nothing
/// of go in as well.
pub(super) fn collect(s: &mut App) {
    let Some(due) = with_shared(|shared| shared.servers.values().any(|joined| !joined.tabs)) else { return };
    let version = Tracked::version(&s.tabs);
    if (!due && s.kernel.slots.untracked(&KNOWN).compared == Some(version)) || !syncs(s) {
        return;
    }
    let tabs = open(s);
    let known = s.kernel.slots.get_mut(&KNOWN).tabs.replace(tabs.clone());
    let (now, window, listed) = (*s.now_ms, s.window.id.clone(), listed());
    with_shared(|shared| {
        shared.join_tabs(&tabs, now);
        let before = match shared.window.replace(window.clone()) {
            // The first window closed, and this one's own tabs go in.
            Some(last) if last != window => Vec::new(),
            Some(_) => known.unwrap_or_default(),
            // At the start there is nothing to compare with: the shared ones decide.
            None => return,
        };
        shared.edit_tabs(&before, &tabs, &listed, now);
    });
    settle(s);
}

impl Shared {
    fn join_tabs(&mut self, tabs: &[PinRef], now: i64) {
        let mut new = Vec::new();
        for (server, joined) in &mut self.servers {
            if !joined.tabs {
                joined.tabs = true;
                new.push(server.clone());
            }
        }
        if new.is_empty() {
            return;
        }
        self.version += 1;
        let list = self.list(OPEN);
        let wanted = merge(refs(&list), tabs, |tab| new.contains(&tab.server) && !self.knows(&tab.server, OPEN, &tab.session_id));
        self.arrange(OPEN, &list, &pairs(&wanted), now);
    }

    fn edit_tabs(&mut self, before: &[PinRef], after: &[PinRef], listed: &[ServerKey], now: i64) {
        let mut list = self.list(OPEN);
        for tab in before {
            if !after.contains(tab) && listed.contains(&tab.server) {
                self.take_back(OPEN, &mut list, tab, now);
            }
        }
        let stayed = before.iter().filter(|tab| after.contains(tab));
        let moved = !stayed.eq(after.iter().filter(|tab| before.contains(tab)));
        // Only what someone moved gets a new place: the rest may stand elsewhere in another app.
        let wanted = if moved { after.to_vec() } else { merge(refs(&list), after, |tab| !before.contains(tab)) };
        self.arrange(OPEN, &list, &pairs(&wanted), now);
    }
}

/// Opens, closes and moves the window's tabs as the shared sidebar has them, behind the page that
/// shows. Drafts and the tabs of a server that isn't followed stay, in place. A tab closed here
/// is in Recently closed. Whether anything changed.
pub(super) fn follow(s: &mut App, tx: &mut Tx) -> bool {
    let Some(version) = with_shared(|shared| shared.version) else { return false };
    let known = s.kernel.slots.untracked(&KNOWN);
    if known.shown == version || known.tabs.is_none() || !syncs(s) {
        return false;
    }
    s.kernel.slots.get_mut(&KNOWN).shown = version;
    let listed = listed();
    let followed = with_shared(|shared| {
        let servers: Vec<ServerKey> = shared.servers.keys().filter(|server| listed.contains(server)).cloned().collect();
        let mut tabs = refs(&shared.list(OPEN));
        tabs.retain(|tab| servers.contains(&tab.server));
        (servers, tabs)
    });
    let Some((servers, shared)) = followed else { return false };
    let mine: Vec<String> = s.tabs.iter().map(Tab::uid).collect();
    let own = s.tabs.iter().filter(|tab| tab.is_draft() || !servers.contains(&tab.server) || starting(s, tab));
    let own: Vec<String> = own.map(Tab::uid).collect();
    let uids = shared.iter().map(|tab| session_uid(&tab.server, &tab.session_id)).collect();
    let next = merge(uids, &mine, |uid| own.contains(uid));

    let before = Tracked::version(&s.tabs);
    let closed: Vec<String> = mine.iter().filter(|uid| !next.contains(uid)).cloned().collect();
    s.close_tabs_bulk(&closed, tx);
    for tab in &shared {
        if mine.contains(&session_uid(&tab.server, &tab.session_id)) {
            continue;
        }
        let opened = runtime::with_server(s, &tab.server, |s| s.open_in_background(&tab.session_id));
        if opened.is_none() {
            // The window hasn't joined the server yet, which names the tab once it has.
            s.tabs.push(Tab::session_on(tab.session_id.as_str(), tab.server.clone(), "", ""));
            s.save_tabs();
        }
    }
    sections::follow_tabs(s, &next);
    settle(s);
    Tracked::version(&s.tabs) != before
}