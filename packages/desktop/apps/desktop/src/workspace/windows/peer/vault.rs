//! Shared per-server session data ([`ServerData`]), checkout vault ([`Vault`]), and non-swapping
//! cell-version snapshots ([`ParkedVaultCells`]).

#[cfg(not(target_arch = "wasm32"))]
use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use opencode_kit::model::{Inbox, Pending, Project, SessionInfo, Transcript};
use rune::Tracked;
use rustc_hash::FxHashSet;

use crate::App;

/// One server's session data. Its fields are whole `Tracked` cells, traded with the window's
/// as they are, so a cell keeps its id and version from window to window: a region or cache
/// keyed on a version holds across turns until some window writes the cell.
#[derive(Default)]
pub struct ServerData {
    pub(super) recent_page: Tracked<crate::recent_page::Page>,
    pub(super) recent_reload: crate::recent_page::Reload,
    pub(super) projects: Tracked<Vec<Project>>,
    pub(super) sessions: Tracked<Vec<SessionInfo>>,
    pub(super) transcripts: Tracked<HashMap<String, Transcript>>,
    pub(super) transcript_edits: crate::events::TranscriptEdits,
    pub(super) running: Tracked<HashSet<String>>,
    pub(super) stops: Tracked<crate::stop::Stops>,
    pub(super) requests: Tracked<HashSet<(String, String)>>,
    pub(super) pending: Tracked<Vec<Pending>>,
    pub(super) inboxes: Tracked<HashMap<String, Inbox>>,
    /// The prompts on their way to the server, from any of its windows (`send_failed`).
    pub(super) unsent: Tracked<crate::send_failed::Log>,
    /// The index the palette and Home search the sessions in: one for all the server's windows.
    pub(super) session_search: crate::switcher::search_index::SessionSearch,
}

/// Trades every field of `ServerData` with `App`'s disjoint fields in place. Exhaustive
/// destructuring keeps [`ServerData::swap`] and `peer::swap_local` in sync at compile time.
macro_rules! swap_with_app {
    ($data:expr, $app:expr) => {{
        let $crate::windows::peer::ServerData {
            recent_page,
            recent_reload,
            projects,
            sessions,
            transcripts,
            transcript_edits,
            running,
            stops,
            requests,
            pending,
            inboxes,
            unsent,
            session_search,
        } = $data;
        std::mem::swap(recent_page, &mut $app.recent_page);
        std::mem::swap(recent_reload, &mut $app.recent_reload);
        std::mem::swap(projects, &mut $app.projects);
        std::mem::swap(sessions, &mut $app.sessions);
        std::mem::swap(transcripts, &mut $app.transcripts);
        std::mem::swap(transcript_edits, &mut $app.transcript_edits);
        std::mem::swap(running, &mut $app.running);
        std::mem::swap(stops, &mut $app.stops);
        std::mem::swap(requests, &mut $app.requests);
        std::mem::swap(pending, &mut $app.pending);
        std::mem::swap(inboxes, &mut $app.inboxes);
        std::mem::swap(unsent, &mut $app.unsent);
        std::mem::swap(session_search, &mut $app.session_search);
    }};
}

pub(super) use swap_with_app;

#[cfg(not(target_arch = "wasm32"))]
pub(super) type BrowserRpcTuple = [(u64, u64); 6];

#[cfg(not(target_arch = "wasm32"))]
thread_local! {
    static BROWSER_RPC_VER: Cell<u64> = const { Cell::new(1) };
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(crate) fn browser_rpc_ver() -> u64 {
    BROWSER_RPC_VER.with(Cell::get)
}

#[cfg(not(target_arch = "wasm32"))]
#[inline]
pub(super) fn next_browser_rpc_ver() -> u64 {
    BROWSER_RPC_VER.with(|v| {
        let n = v.get().wrapping_add(1).max(1);
        v.set(n);
        n
    })
}

impl ServerData {
    #[cfg(not(target_arch = "wasm32"))]
    #[inline]
    pub(super) fn browser_rpc_tuple(&self) -> BrowserRpcTuple {
        [
            crate::session_cost::sessions_structural_version_cell(
                Tracked::id(&self.sessions),
                Tracked::version(&self.sessions),
            ),
            (Tracked::id(&self.running), Tracked::version(&self.running)),
            (Tracked::id(&self.stops), Tracked::version(&self.stops)),
            (Tracked::id(&self.inboxes), Tracked::version(&self.inboxes)),
            (Tracked::id(&self.pending), Tracked::version(&self.pending)),
            (
                Tracked::id(&self.requests),
                Tracked::version(&self.requests),
            ),
        ]
    }

    /// Trades places with the window's fields: no copies, no allocations, no writes.
    pub(super) fn swap(&mut self, s: &mut App) {
        swap_with_app!(self, s);
    }

    /// Bumps all 10 whole `Tracked` cells in `self` on a permanent switch away from a server,
    /// preserving `transcript_edits`'s epoch across the pure-reactivity touch on `transcripts`.
    pub(super) fn touch_tracked(&mut self) {
        let ServerData {
            recent_page,
            recent_reload: _,
            projects,
            sessions,
            transcripts,
            transcript_edits,
            running,
            stops,
            requests,
            pending,
            inboxes,
            unsent,
            session_search: _,
        } = self;
        Tracked::touch(recent_page);
        Tracked::touch(projects);
        Tracked::touch(sessions);
        let (cell, before) = (Tracked::id(transcripts), Tracked::version(transcripts));
        Tracked::touch(transcripts);
        transcript_edits.note_reactive_touch(cell, before, Tracked::version(transcripts));
        Tracked::touch(running);
        Tracked::touch(stops);
        Tracked::touch(requests);
        Tracked::touch(pending);
        Tracked::touch(inboxes);
        Tracked::touch(unsent);
    }

    /// The window's fields, which it no longer holds.
    pub(super) fn take(s: &mut App) -> ServerData {
        let mut data = ServerData::default();
        data.swap(s);
        data
    }

    /// A window joins with what it read: what this copy lacks goes in (sessions and transcripts
    /// no other window loaded, its projects while none are listed).
    pub(super) fn absorb(&mut self, mut from: ServerData) {
        if self.sessions.is_empty() {
            *self.recent_page = std::mem::take(&mut *from.recent_page);
            self.recent_reload = from.recent_reload;
        }
        if self.projects.is_empty() {
            *self.projects = std::mem::take(&mut *from.projects);
        }
        absorb_unique(&mut self.sessions, &mut from.sessions, |x| x.id.as_str());
        for (id, transcript) in std::mem::take(&mut *from.transcripts) {
            self.transcripts.entry(id).or_insert(transcript);
        }
        self.transcript_edits.absorb_gaps(&mut from.transcript_edits, Tracked::untracked(&self.transcripts));
        self.running.extend(std::mem::take(&mut *from.running));
        self.stops
            .active_sync
            .absorb(std::mem::take(&mut from.stops.active_sync));
        self.requests.extend(std::mem::take(&mut *from.requests));
        absorb_unique(&mut self.pending, &mut from.pending, Pending::id);
        for (id, inbox) in std::mem::take(&mut *from.inboxes) {
            match self.inboxes.entry(id) {
                std::collections::hash_map::Entry::Occupied(mut e) => e.get_mut().absorb_pending_list_reads(&inbox),
                std::collections::hash_map::Entry::Vacant(v) => { v.insert(inbox); }
            }
        }
        self.unsent.absorb(std::mem::take(&mut *from.unsent));
    }

    pub(super) fn visit_user_message_ids(&self, visit: &mut impl FnMut(&str)) {
        for t in self.transcripts.values() {
            for m in &t.messages {
                if let opencode_kit::model::Message::User { id, .. } = m {
                    visit(id);
                }
            }
        }
        for inbox in self.inboxes.values() {
            for item in &inbox.items {
                visit(&item.id);
            }
        }
    }

    pub(super) fn release_list_reads(
        &mut self,
        token: u64,
        win_id: &str,
        server: &opencode_kit::servers::ServerKey,
        states: &crate::session_state::States,
    ) -> bool {
        if !Tracked::untracked(&self.inboxes)
            .values()
            .any(|ib| ib.has_pending_list_read_for(token))
        {
            return false;
        }
        let released: Vec<String> = self
            .inboxes
            .iter_mut()
            .filter_map(|(sid, ib)| ib.release_list_reads(token).then(|| sid.clone()))
            .collect();
        if !super::super::any_other_window_unreported(win_id) {
            let other_shown = super::super::other_windows_shown(win_id, server);
            let sessions = Tracked::untracked(&self.sessions);
            let running = Tracked::untracked(&self.running);
            let unsent = Tracked::untracked(&self.unsent);
            let mut lookup = VaultAncestorLookup {
                sessions,
                states,
                srv: server.as_str(),
                running,
                other_shown: &other_shown,
                multi_release: released.len() > 1,
                parents: None,
                other_shown_set: None,
            };
            let mut removed = false;
            for sid in &released {
                let drop_entry = Tracked::untracked(&self.inboxes)
                    .get(sid)
                    .is_some_and(|ib| ib.is_empty() && !ib.has_pending_list_read())
                    && !unsent.has_unresolved_for_session(sid)
                    && !lookup.is_kept(sid);
                if drop_entry {
                    removed |= self.inboxes.remove(sid).is_some();
                }
            }
            if removed {
                crate::shell::memory_reclaim::trim_inboxes_map(&mut self.inboxes);
            }
        }
        !released.is_empty()
    }

    pub(super) fn clear_list_reads(&mut self) {
        if !Tracked::untracked(&self.inboxes).values().any(Inbox::has_pending_list_read) {
            return;
        }
        for ib in self.inboxes.values_mut() {
            ib.clear_list_reads();
        }
    }
}

/// Appends entries from `src` whose keys are not already present in `dst` or earlier in `src`,
/// preserving existing and first-seen order without bumping `dst` when nothing is added.
fn absorb_unique<T>(dst: &mut Tracked<Vec<T>>, src: &mut Tracked<Vec<T>>, key: fn(&T) -> &str) {
    if Tracked::untracked(src).is_empty() {
        return;
    }
    let incoming = std::mem::take(&mut **src);
    let dst_len = Tracked::untracked(dst).len();
    if let [only] = incoming.as_slice() {
        let target = key(only);
        if Tracked::untracked(dst)
            .iter()
            .any(|item| key(item) == target)
        {
            return;
        }
        if dst_len == 0 {
            **dst = incoming;
        } else {
            dst.extend(incoming);
        }
        return;
    }
    let mut add_count = 0usize;
    let keep: Vec<bool> = {
        let mut seen: FxHashSet<&str> = FxHashSet::with_capacity_and_hasher(
            dst_len.saturating_add(incoming.len()),
            Default::default(),
        );
        for item in Tracked::untracked(dst) {
            seen.insert(key(item));
        }
        incoming
            .iter()
            .map(|item| {
                let fresh = seen.insert(key(item));
                if fresh {
                    add_count += 1;
                }
                fresh
            })
            .collect()
    };
    if add_count == 0 {
        return;
    }
    if add_count == incoming.len() {
        if dst_len == 0 {
            **dst = incoming;
        } else {
            dst.extend(incoming);
        }
        return;
    }
    let out = &mut **dst;
    out.reserve(add_count);
    for (item, take) in incoming.into_iter().zip(keep) {
        if take {
            out.push(item);
        }
    }
}

const SESSION_INDEX_THRESHOLD: usize = 16;
const SHOWN_INDEX_THRESHOLD: usize = 8;

/// Lazy, transient SipHash indexes for parked-vault ancestor walks in `release_list_reads`.
struct VaultAncestorLookup<'a> {
    sessions: &'a [SessionInfo],
    states: &'a crate::session_state::States,
    srv: &'a str,
    running: &'a HashSet<String>,
    other_shown: &'a [String],
    multi_release: bool,
    parents: Option<HashMap<&'a str, Option<&'a str>>>,
    other_shown_set: Option<HashSet<&'a str>>,
}

impl<'a> VaultAncestorLookup<'a> {
    fn is_kept<'b>(&mut self, sid: &'b str) -> bool
    where
        'a: 'b,
    {
        let mut seen = [""; 33];
        let mut len = 0usize;
        let mut cur = sid;
        while len < seen.len() {
            if self.running.contains(cur) || self.is_shown_elsewhere(cur, len) {
                return true;
            }
            seen[len] = cur;
            len += 1;
            let parent: Option<&'b str> = self.parent_of(cur);
            let Some(p) = parent.filter(|p| !p.is_empty() && !seen[..len].contains(p)) else {
                break;
            };
            cur = p;
        }
        false
    }

    fn is_shown_elsewhere(&mut self, cur: &str, hop: usize) -> bool {
        if let Some(set) = &self.other_shown_set {
            return set.contains(cur);
        }
        if self.other_shown.len() > SHOWN_INDEX_THRESHOLD && (self.multi_release || hop > 0) {
            let set: HashSet<&'a str> = self.other_shown.iter().map(String::as_str).collect();
            let found = set.contains(cur);
            self.other_shown_set = Some(set);
            return found;
        }
        self.other_shown.iter().any(|r| r == cur)
    }

    fn parent_of(&mut self, cur: &str) -> Option<&'a str> {
        let from_sessions = if let Some(index) = &self.parents {
            index.get(cur).copied()
        } else if self.multi_release && self.sessions.len() > SESSION_INDEX_THRESHOLD {
            let mut index = HashMap::with_capacity(self.sessions.len());
            for info in self.sessions {
                index.entry(info.id.as_str()).or_insert(info.parent.as_deref());
            }
            let found = index.get(cur).copied();
            self.parents = Some(index);
            found
        } else {
            self.sessions
                .iter()
                .find(|x| x.id == cur)
                .map(|info| info.parent.as_deref())
        };
        match from_sessions {
            Some(parent) => parent,
            None => self.states.parent(self.srv, cur),
        }
    }
}

/// The peer's half of the copy's trade with the window whose turn it is. A turn trades `data`
/// with the window's fields in place, so no cell is made or dropped for it.
pub(super) struct Vault {
    /// [`At::Home`]: the copy. [`At::Out`]: the window's own empty cells, which go back into its
    /// fields when its turn ends.
    pub(super) data: ServerData,
    pub(super) at: At,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) rpc_tuple: BrowserRpcTuple,
    #[cfg(not(target_arch = "wasm32"))]
    pub(super) rpc_ver: u64,
}

#[cfg(not(target_arch = "wasm32"))]
impl Vault {
    #[inline]
    pub(super) fn sync_browser_rpc(&mut self) -> u64 {
        let tuple = self.data.browser_rpc_tuple();
        if tuple != self.rpc_tuple {
            self.rpc_tuple = tuple;
            self.rpc_ver = next_browser_rpc_ver();
        }
        self.rpc_ver
    }
}

/// Where the copy is.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum At {
    Home,
    Out { token: u64 },
}

/// Non-swapping O(1) snapshot of parked `ServerData` cell versions and cold-pack counters.
#[derive(Clone, Copy)]
pub(crate) struct ParkedVaultCells {
    pub(crate) sessions: (u64, u64),
    pub(crate) projects: (u64, u64),
    pub(crate) recent_page: (u64, u64),
    pub(crate) running: (u64, u64),
    pub(crate) stops: (u64, u64),
    pub(crate) requests: (u64, u64),
    pub(crate) pending: (u64, u64),
    pub(crate) inboxes: (u64, u64),
    pub(crate) synced: bool,
    pub(crate) transcripts_len: usize,
    pub(crate) unpack_seq: u64,
    pub(crate) turn_or_tool_settled_seq: u64,
}

impl ParkedVaultCells {
    pub(super) fn from_data(d: &ServerData) -> Self {
        #[inline]
        fn cv<T>(t: &Tracked<T>) -> (u64, u64) {
            (Tracked::id(t), Tracked::version(t))
        }
        Self {
            sessions: cv(&d.sessions),
            projects: cv(&d.projects),
            recent_page: cv(&d.recent_page),
            running: cv(&d.running),
            stops: cv(&d.stops),
            requests: cv(&d.requests),
            pending: cv(&d.pending),
            inboxes: cv(&d.inboxes),
            synced: Tracked::untracked(&d.stops).active_sync.synced(),
            transcripts_len: Tracked::untracked(&d.transcripts).len(),
            unpack_seq: d.transcript_edits.unpack_seq(),
            turn_or_tool_settled_seq: d.transcript_edits.turn_or_tool_settled_seq(),
        }
    }

    /// Non-cost structural `(id, version)` of parked `sessions`; `self.sessions` stays raw for lineage callers.
    #[inline]
    pub(crate) fn sessions_structural(&self, s: &App) -> (u64, u64) {
        crate::session_cost::sessions_structural_version_for(s, self.sessions.0, self.sessions.1)
    }
}

#[cfg(feature = "perf-monitor")]
impl super::Link {
    /// Returns parked `ServerData::{projects, sessions}` `Vec` capacities without swapping or
    /// subscribing (`None` when the vault is checked out or currently borrowed).
    pub(crate) fn parked_vec_capacities(&self) -> Option<(usize, usize)> {
        let read = |d: &ServerData| {
            (Tracked::untracked(&d.projects).capacity(), Tracked::untracked(&d.sessions).capacity())
        };
        match &self.peer {
            Some(peer) => {
                let vault = peer.vault.try_borrow().ok()?;
                (vault.at == At::Home).then(|| read(&vault.data))
            }
            None => {
                let local = self.local.try_borrow().ok()?;
                Some(read(&local))
            }
        }
    }
}
