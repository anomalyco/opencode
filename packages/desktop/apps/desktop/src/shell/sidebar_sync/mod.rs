//! Experimental › Sync sidebar: every app connected to a server shows the same sidebar. The server
//! keeps it in one space (`opencode_sidebar` has the format and the rules), and this follows that
//! space on every listed server. Pinned sessions (`pins`), sections (`sections`), open sessions
//! (`open`), hidden ones (`hides`), projects (`projects`) and the List options (`layout`) sync.
//!
//! The first time a server is followed, what this app has and the shared sidebar lacks is added to
//! it. From then on the shared one decides. Edits show at once, wait here until the server has
//! them, and are kept across restarts. Off, nothing here runs and the sidebar is this app's alone.

#![forbid(unsafe_code)]

mod hides;
mod layout;
mod lists;
mod open;
mod pins;
mod projects;
mod sections;

use std::cell::RefCell;
use std::collections::BTreeMap;
use std::rc::{Rc, Weak};

use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::{Space, SpaceCopy, SpaceWritten};
use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Change, Copies, Entries, SPACE};
use rune::Tx;
use serde::{Deserialize, Serialize};

use crate::App;
use crate::servers::runtime;
use crate::windows::peer::ServerPeer;

pub use hides::{changed as hide_changed, replied};
pub use layout::changed as navigation_changed;
pub use pins::changed as pins_changed;
pub use projects::{projects_closed, projects_ordered};
pub use sections::changed as sections_changed;

const GLOBAL: &str = "opencode.global.dat";
/// What each followed server last held, and the edits it doesn't have yet.
const ROW: &str = "sidebar.shared";

/// The version of the shared sidebar the window shows.
static SHOWN: Slot<u64> = Slot::new();

/// A server's shared sidebar, kept across restarts.
#[derive(Default, Serialize, Deserialize)]
struct Joined {
    copy: SpaceCopy,
    /// Edits the server doesn't have yet, oldest first.
    waiting: Vec<Change>,
    /// Whether the first window's tabs went in, which may be after the rest: another window may
    /// be the one to follow the server first.
    tabs: bool,
}

impl Joined {
    /// The server's copy with the waiting edits on top.
    fn shown(&self) -> Entries {
        let mut entries = self.copy.entries.clone();
        for change in &self.waiting {
            opencode_sidebar::apply(&mut entries, change);
        }
        entries
    }
}

/// The connection to one server's space.
struct Link {
    key: ServerKey,
    peer: Weak<ServerPeer>,
    space: Space,
    /// How many of the waiting edits the write on its way covers; 0 when none is.
    sent: usize,
}

struct Shared {
    /// By server. A server is here once this app's own sidebar went into its space.
    servers: BTreeMap<ServerKey, Joined>,
    links: Vec<Link>,
    /// The listed servers `links` were made for, once each had a stream.
    linked: Option<u64>,
    /// Changes whenever `servers` does.
    version: u64,
    /// The version in storage.
    saved: u64,
    /// The version `pass_on` last looked at.
    passed: u64,
    /// The window whose tabs were last compared.
    window: Option<String>,
}

enum Sync {
    Off,
    On(Box<Shared>),
}

thread_local! {
    static SYNC: RefCell<Sync> = const { RefCell::new(Sync::Off) };
}

/// Runs `f` on the shared sidebar, when it syncs.
fn with_shared<R>(f: impl FnOnce(&mut Shared) -> R) -> Option<R> {
    SYNC.with_borrow_mut(|sync| match sync {
        Sync::On(shared) => Some(f(shared)),
        Sync::Off => None,
    })
}

/// Whether the sidebar syncs.
pub fn on() -> bool {
    with_shared(|_| ()).is_some()
}

pub struct SidebarSyncFeature;

impl Feature<App> for SidebarSyncFeature {
    fn id(&self) -> &'static str {
        "feature.sidebar-sync"
    }

    fn register(&self, builder: &mut KernelBuilder<App>) {
        builder.register_slot(&SHOWN);
        builder.register_slot(&open::KNOWN);
        builder.schedule(crate::tick::stage::REACT_SHELL, "sidebar-sync.poll", |s, _, tx| poll(s, tx));
    }
}

/// Follows the listed servers while the switch is on. True when the window's sidebar changed.
fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if !s.live() || !crate::storage::is_ready() {
        return false;
    }
    let now = *s.now_ms;
    switch(s, now);
    let new = with_shared(|shared| {
        shared.keep_links();
        shared.hear(now)
    });
    let Some(new) = new else { return false };
    for server in new {
        hydrate(s);
        pins::join(s, &server, now);
        sections::join(s, &server, now);
        projects::join(s, &server, now);
        hides::join(&server, now);
        layout::join(s);
    }
    open::collect(s);
    with_shared(|shared| {
        shared.pass_on();
        shared.send();
    });
    let lists = follow(s, tx, now);
    open::follow(s, tx) || lists
}

/// Reads what the window keeps, which may not be read yet and would be lost.
fn hydrate(s: &mut App) {
    s.hydrate_deferred_launch();
    crate::session_menu::hydrate(s);
}

/// Turns syncing on or off with the setting.
fn switch(s: &mut App, now: i64) {
    let on = s.settings.sync_sidebar();
    SYNC.with_borrow_mut(|sync| match (std::mem::replace(sync, Sync::Off), on) {
        (Sync::Off, false) => {}
        (Sync::On(shared), true) => *sync = Sync::On(shared),
        (Sync::Off, true) => *sync = Sync::On(Box::new(Shared::load(now))),
        (Sync::On(shared), false) => {
            for link in shared.links {
                link.space.close();
            }
            // What changes here while it's off counts as this app's own the next time it's on.
            if s.persists() {
                crate::storage::delete(GLOBAL, ROW);
            }
        }
    });
}

/// Shows the shared sidebar's newest version in the window. Whether anything changed.
fn follow(s: &mut App, tx: &mut Tx, now: i64) -> bool {
    let Some(version) = with_shared(|shared| shared.version) else { return false };
    if *s.kernel.slots.untracked(&SHOWN) == version {
        return false;
    }
    *s.kernel.slots.get_mut(&SHOWN) = version;
    if s.persists() {
        with_shared(Shared::save);
    }
    hydrate(s);
    let pins = pins::follow(s);
    let sections = sections::follow(s);
    let projects = projects::follow(s);
    let hides = hides::follow(s, now);
    let layout = layout::follow(s, tx);
    // These lay the tabs out again, which nobody did by hand.
    open::settle(s);
    pins || sections || projects || hides || layout
}

/// A server's projects were read, with the closed ones as this app last stored them: `follow`
/// goes over them again.
pub fn projects_loaded(s: &mut App) {
    if on() {
        *s.kernel.slots.get_mut(&SHOWN) = 0;
    }
}

/// Server `key` was removed from the app. Its own sidebar stays as it is.
pub fn forget(key: &ServerKey) {
    with_shared(|shared| {
        shared.links.retain(|link| link.key != *key);
        shared.servers.remove(key);
        shared.version += 1;
    });
}

#[cfg(feature = "perf-monitor")]
pub fn estimated_bytes() -> usize {
    with_shared(|shared| {
        let entries = shared.servers.values().flat_map(|joined| &joined.copy.entries);
        entries.map(|(key, value)| key.capacity() + value.capacity()).sum()
    })
    .unwrap_or(0)
}

impl Shared {
    fn load(now: i64) -> Shared {
        let servers = crate::storage::json(GLOBAL, ROW).and_then(|row| serde_json::from_value(row).ok()).unwrap_or_default();
        // The time, so versions start above any a window showed before this was last turned off.
        let version = now.unsigned_abs();
        Shared { servers, links: Vec::new(), linked: None, version, saved: version, passed: 0, window: None }
    }

    fn save(&mut self) {
        if self.saved == self.version {
            return;
        }
        self.saved = self.version;
        if let Ok(row) = serde_json::to_value(&self.servers) {
            crate::storage::set_json(GLOBAL, ROW, &row);
        }
    }

    /// Keeps one link for each listed server's stream.
    fn keep_links(&mut self) {
        let version = runtime::version();
        if self.linked == Some(version) && self.links.iter().all(|l| l.peer.strong_count() > 0) {
            return;
        }
        self.linked = Some(version);
        let mut old = std::mem::take(&mut self.links);
        for listed in runtime::listed() {
            if listed.signed_out {
                continue;
            }
            let Some(peer) = runtime::peer(&listed.key) else {
                // No window has joined it yet: look again next time.
                self.linked = None;
                continue;
            };
            let same = |l: &Link| l.key == listed.key && l.peer.upgrade().is_some_and(|p| Rc::ptr_eq(&p, &peer));
            if let Some(at) = old.iter().position(same) {
                self.links.push(old.swap_remove(at));
                continue;
            }
            let copy = self.servers.get(&listed.key).map(|joined| joined.copy.clone());
            let space = peer.space(listed.server.clone(), SPACE, copy);
            self.links.push(Link { key: listed.key, peer: Rc::downgrade(&peer), space, sent: 0 });
        }
        for link in old {
            link.space.close();
        }
    }

    /// Takes what the servers said. Returns the ones followed for the first time.
    fn hear(&mut self, now: i64) -> Vec<ServerKey> {
        let mut new = Vec::new();
        for link in &mut self.links {
            let was_live = link.space.live();
            let (heard, written) = link.space.poll();
            let live = link.space.live();
            if !heard {
                continue;
            }
            if live && !self.servers.contains_key(&link.key) {
                self.servers.insert(link.key.clone(), Joined::default());
                new.push(link.key.clone());
            }
            let Some(joined) = self.servers.get_mut(&link.key) else { continue };
            if let Some(copy) = link.space.copy()
                && joined.copy != *copy
            {
                joined.copy = copy.clone();
                self.version += 1;
            }
            if let Some(written) = written {
                let sent = std::mem::take(&mut link.sent);
                if written != SpaceWritten::Lost {
                    joined.waiting.drain(..sent);
                    self.version += 1;
                }
            }
            if live && !was_live {
                joined.waiting.extend(opencode_sidebar::expired(&joined.copy.entries, now));
            }
        }
        new
    }

    /// Every server's copy with its waiting edits on top.
    fn copies(&self) -> Copies {
        self.servers.iter().map(|(server, joined)| (server.as_str().to_owned(), joined.shown())).collect()
    }

    /// Brings servers with an older copy of a section or a setting up to date.
    fn pass_on(&mut self) {
        if self.passed == self.version || self.servers.len() < 2 {
            return;
        }
        for (server, change) in opencode_sidebar::pass_on(&self.copies()) {
            self.edit(&ServerKey::new(&server), vec![change]);
        }
        self.passed = self.version;
    }

    /// Adds edits of `server`'s sidebar.
    fn edit(&mut self, server: &ServerKey, changes: Vec<Change>) {
        let Some(joined) = self.servers.get_mut(server) else { return };
        joined.waiting.extend(changes);
        self.version += 1;
    }

    /// Sends each server the edits that wait for it, one write at a time so they can't arrive in
    /// the wrong order.
    fn send(&mut self) {
        for link in &mut self.links {
            let Some(joined) = self.servers.get_mut(&link.key) else { continue };
            if !link.space.live() || link.sent > 0 || joined.waiting.is_empty() {
                continue;
            }
            let (writes, covered) = opencode_sidebar::next_write(&joined.copy.entries, &joined.waiting);
            if writes.is_empty() {
                // The server already has these, or something newer.
                joined.waiting.drain(..covered);
                self.version += 1;
                continue;
            }
            link.sent = covered;
            link.space.write(writes);
        }
    }
}