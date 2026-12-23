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

use opencode_feature_settings::new_navigation::NavigationSettings;
use opencode_kernel::{Feature, KernelBuilder, Slot};
use opencode_kit::client::{Space, SpaceCopy, SpaceWritten};
use opencode_kit::servers::ServerKey;
use opencode_sidebar::{Change, Copies, Entries, SPACE};
use rune::Tx;
use serde_json::{Value, json};

use crate::App;
use crate::servers::runtime;
use crate::windows::peer::ServerPeer;

pub use hides::replied;
pub use pins::{before, changed};
pub use projects::{projects_closed, projects_ordered};
pub use sections::changed as sections_changed;

const GLOBAL: &str = "opencode.global.dat";
/// What each followed server last held, and the edits it doesn't have yet.
const ROW: &str = "sidebar.shared";

/// The version of the shared sidebar the window shows.
static SHOWN: Slot<u64> = Slot::new();
/// The version whose settings it shows.
static SHOWN_LAYOUT: Slot<u64> = Slot::new();

/// A server's shared sidebar, kept across restarts.
#[derive(Default)]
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

/// Whether edits can go to a server.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Not caught up with the server, so nothing is sent.
    Behind,
    Ready,
    /// A write went missing: the next one waits for a new edit or connection.
    Held,
}

/// The connection to one server's space.
struct Link {
    key: ServerKey,
    peer: Weak<ServerPeer>,
    space: Space,
    phase: Phase,
    /// How many of the waiting edits the write on its way covers.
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
    hides: hides::Known,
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
        builder.register_slot(&SHOWN_LAYOUT);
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
    if on() {
        crate::session_menu::hydrate(s);
        hides::collect(now);
    }
    let new = with_shared(|shared| {
        shared.keep_links();
        shared.hear(now)
    });
    let Some(new) = new else { return false };
    for server in new {
        // What the window keeps may not be read yet.
        s.hydrate_deferred_launch();
        with_shared(|shared| shared.add(&server));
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
    let lists = follow(s);
    let tabs = open::follow(s, tx);
    let hides = hides::follow(s, now);
    follow_layout(s, tx) || lists || tabs || hides
}

/// Shows the shared settings' newest version in the window. Whether anything changed.
fn follow_layout(s: &mut App, tx: &mut Tx) -> bool {
    let Some(version) = with_shared(|shared| shared.version) else { return false };
    if *s.kernel.slots.untracked(&SHOWN_LAYOUT) == version {
        return false;
    }
    *s.kernel.slots.get_mut(&SHOWN_LAYOUT) = version;
    layout::follow(s, tx)
}

/// The window changed its settings, which were `before` (`Settings::to_json`).
pub fn settings_changed(s: &App, before: &Value) {
    if on() {
        layout::changed(s, &NavigationSettings::from_json(&before["newNavigation"]));
    }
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
fn follow(s: &mut App) -> bool {
    let Some(version) = with_shared(|shared| shared.version) else { return false };
    if *s.kernel.slots.untracked(&SHOWN) == version {
        return false;
    }
    *s.kernel.slots.get_mut(&SHOWN) = version;
    if s.persists() {
        with_shared(Shared::save);
    }
    // As in `poll`: what isn't read yet would be lost.
    s.hydrate_deferred_launch();
    let pins = pins::follow(s);
    let sections = sections::follow(s);
    let projects = projects::follow(s);
    // These lay the tabs out again, which nobody did by hand.
    open::settle(s);
    projects || sections || pins
}

/// A server's projects were read, with the closed ones as this app last stored them: `follow`
/// goes over them again.
pub fn projects_loaded(s: &mut App) {
    if on() {
        *s.kernel.slots.get_mut(&SHOWN) = 0;
    }
}

impl Shared {
    fn load(now: i64) -> Shared {
        let mut servers = BTreeMap::new();
        let row = crate::storage::json(GLOBAL, ROW).unwrap_or_default();
        for (key, saved) in row.as_object().into_iter().flatten() {
            servers.insert(ServerKey::new(key), from_json(saved));
        }
        // The time, so versions start above any a window showed before this was last turned off.
        let version = now.unsigned_abs();
        Shared { servers, links: Vec::new(), linked: None, version, saved: version, passed: 0, hides: hides::Known::default(), window: None }
    }

    fn save(&mut self) {
        if self.saved == self.version {
            return;
        }
        self.saved = self.version;
        let row: serde_json::Map<String, Value> = self.servers.iter().map(|(key, joined)| (key.as_str().to_owned(), to_json(joined))).collect();
        crate::storage::set_json(GLOBAL, ROW, &Value::Object(row));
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
            let same = |l: &Link| l.peer.upgrade().is_some_and(|p| Rc::ptr_eq(&p, &peer));
            // Another name of a server already followed.
            if self.links.iter().any(same) {
                continue;
            }
            if let Some(at) = old.iter().position(|l| l.key == listed.key && same(l)) {
                self.links.push(old.swap_remove(at));
                continue;
            }
            let copy = self.servers.get(&listed.key).map(|joined| joined.copy.clone());
            let space = peer.space(listed.server.clone(), SPACE, copy);
            self.links.push(Link { key: listed.key, peer: Rc::downgrade(&peer), space, phase: Phase::Behind, sent: 0 });
        }
        for link in old {
            link.space.close();
        }
    }

    /// Takes what the servers said. Returns the ones caught up with for the first time.
    fn hear(&mut self, now: i64) -> Vec<ServerKey> {
        let mut new = Vec::new();
        for link in &mut self.links {
            let (heard, written) = link.space.poll();
            if !heard {
                continue;
            }
            let joined = self.servers.get_mut(&link.key);
            let Some(joined) = joined else {
                if link.space.live() {
                    new.push(link.key.clone());
                    link.phase = Phase::Ready;
                }
                continue;
            };
            if let Some(copy) = link.space.copy()
                && joined.copy != *copy
            {
                joined.copy = copy.clone();
                self.version += 1;
            }
            if let Some(written) = written {
                let sent = std::mem::take(&mut link.sent);
                match written {
                    SpaceWritten::Done | SpaceWritten::Refused => {
                        joined.waiting.drain(..sent);
                        self.version += 1;
                    }
                    SpaceWritten::Lost => link.phase = Phase::Held,
                }
            }
            if !link.space.live() {
                link.phase = Phase::Behind;
            } else if link.phase == Phase::Behind {
                link.phase = Phase::Ready;
                joined.waiting.extend(opencode_sidebar::expired(&joined.copy.entries, now));
            }
        }
        new
    }

    /// Follows `server` from now on.
    fn add(&mut self, server: &ServerKey) {
        let Some(copy) = self.links.iter().find(|l| l.key == *server).and_then(|l| l.space.copy()) else { return };
        self.servers.insert(server.clone(), Joined { copy: copy.clone(), ..Joined::default() });
        self.version += 1;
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
        if let Some(link) = self.links.iter_mut().find(|l| l.key == *server && l.phase == Phase::Held) {
            link.phase = Phase::Ready;
        }
    }

    /// Sends each server the edits that wait for it, one write at a time.
    fn send(&mut self) {
        for link in &mut self.links {
            let Some(joined) = self.servers.get_mut(&link.key) else { continue };
            while link.phase == Phase::Ready && !link.space.writing() && !joined.waiting.is_empty() {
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
}

fn to_json(joined: &Joined) -> Value {
    let waiting: Vec<Value> = joined.waiting.iter().map(|c| json!({ "key": c.key, "fields": c.fields, "at": c.at })).collect();
    json!({ "cursor": joined.copy.cursor, "entries": joined.copy.entries, "waiting": waiting, "tabs": joined.tabs })
}

fn from_json(v: &Value) -> Joined {
    let mut joined = Joined { tabs: v["tabs"].as_bool().unwrap_or_default(), ..Joined::default() };
    joined.copy.cursor = v["cursor"].as_str().unwrap_or_default().to_owned();
    for (key, value) in v["entries"].as_object().into_iter().flatten() {
        if let Some(value) = value.as_str() {
            joined.copy.entries.insert(key.clone(), value.to_owned());
        }
    }
    for change in v["waiting"].as_array().into_iter().flatten() {
        if let (Some(key), Some(at)) = (change["key"].as_str(), change["at"].as_i64()) {
            joined.waiting.push(Change { key: key.to_owned(), fields: change["fields"].as_object().cloned(), at });
        }
    }
    joined
}
