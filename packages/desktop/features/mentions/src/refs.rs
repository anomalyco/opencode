//! Session ids named in replies and prompts (`session_view::session_chips`): what each stands
//! for, a quiet one-time lookup for one the window hasn't listed, and the chip's right-click menu.

use std::cell::RefCell;
use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet, VecDeque};

use opencode_kit::client::Request;
use opencode_kit::mention::SessionRef;
use opencode_kit::model::SharedStr;
use opencode_kit::servers::ServerKey;
use rune::{Icon, PointerPress, Tx};

use crate::{MentionsHost, title_of};

pub const OPEN_SESSION: &str = "session-ref-open";
pub const COPY_ID: &str = "session-chip-copy-id";
pub const COPY_TITLE: &str = "session-ref-copy-title";

/// One entry in a right-click context menu requested by a session reference.
pub struct ContextMenuItem {
    pub id: &'static str,
    pub label: &'static str,
    pub icon: Option<&'static Icon>,
}

/// Context menu specification passed to [`MentionsHost::open_context_menu`].
pub struct ContextMenuSpec {
    pub label: &'static str,
    pub min_width: f32,
    pub items: Vec<ContextMenuItem>,
}

/// Soft upper bound on session-lookup IDs held in memory between maintenance sweeps; entries
/// already resolved or from prior epochs evict first so outstanding lookups never re-storm.
const MAX_ASKED: usize = 512;
/// Hard safety ceiling if a single epoch dispatches a pathological burst of unresolved lookups.
const HARD_MAX_ASKED: usize = 2048;

enum AskedPeers {
    One(ServerKey),
    Many(Vec<ServerKey>),
}

impl AskedPeers {
    fn any(&self, mut pred: impl FnMut(&ServerKey) -> bool) -> bool {
        match self {
            Self::One(srv) => pred(srv),
            Self::Many(srvs) => srvs.iter().any(pred),
        }
    }

    fn push(&mut self, server: ServerKey) {
        match self {
            Self::One(first) => {
                let prev = first.clone();
                *self = Self::Many(vec![prev, server]);
            }
            Self::Many(srvs) => srvs.push(server),
        }
    }

    fn retain(&mut self, mut keep: impl FnMut(&ServerKey) -> bool) -> bool {
        match self {
            Self::One(srv) => keep(srv),
            Self::Many(srvs) => {
                srvs.retain(keep);
                !srvs.is_empty()
            }
        }
    }

    fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        match self {
            Self::One(srv) => crate::bytes::server_key_bytes(srv, seen_bytes),
            Self::Many(srvs) => {
                let mut total = srvs.capacity().saturating_mul(size_of::<ServerKey>());
                for srv in srvs {
                    total = total.saturating_add(crate::bytes::server_key_bytes(srv, seen_bytes));
                }
                total
            }
        }
    }
}

fn remove_asked(asked: &mut HashMap<SharedStr, AskedPeers>, server: &ServerKey, id: &SharedStr) {
    if asked.get_mut(id.as_str()).is_some_and(|peers| !peers.retain(|srv| srv != server)) {
        asked.remove(id.as_str());
    }
}

#[derive(Default)]
struct LookupsInner {
    asked: HashMap<SharedStr, AskedPeers>,
    order: VecDeque<(ServerKey, SharedStr, u64)>,
    epoch: u64,
}

fn shrink_lookups(inner: &mut LookupsInner) {
    if inner.asked.is_empty() {
        if inner.asked.capacity() > 0 { inner.asked.shrink_to_fit(); }
        if inner.order.capacity() > 0 { inner.order.shrink_to_fit(); }
        return;
    }
    if inner.asked.capacity() > inner.asked.len().max(16).saturating_mul(2) {
        let len = inner.asked.len();
        inner.asked.shrink_to(len);
    }
    if inner.order.capacity() > inner.order.len().max(16).saturating_mul(2) {
        inner.order.shrink_to_fit();
    }
}

/// The ids asked about once per server (a row asks on every build, even after a miss), bounded in
/// FIFO order.
#[derive(Default)]
pub struct Lookups {
    inner: RefCell<LookupsInner>,
}

impl Lookups {
    /// Marks `(server, id)` as looked up (treating alias keys matching `same_peer` as the same
    /// server); returns `true` the first time it is seen. Reclaims already-resolved entries on
    /// `server` and older-epoch entries before enforcing the soft cap so in-flight current-epoch
    /// lookups stay deduplicated.
    pub fn mark_asked_on(
        &self,
        server: &ServerKey,
        id: &str,
        is_resolved: impl Fn(&str) -> bool,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.asked.get(id).is_some_and(|peers| peers.any(|srv| same_peer(srv, server))) {
            return false;
        }
        let LookupsInner { asked, order, epoch } = &mut *inner;
        if order.len() >= MAX_ASKED {
            order.retain(|(srv, old_id, _)| {
                if same_peer(srv, server) && is_resolved(old_id.as_str()) {
                    remove_asked(asked, srv, old_id);
                    false
                } else {
                    true
                }
            });
            let cur_epoch = *epoch;
            while order.len() >= MAX_ASKED
                && order.front().is_some_and(|(_, _, ep)| *ep < cur_epoch)
                && let Some((srv, old_id, _)) = order.pop_front()
            {
                remove_asked(asked, &srv, &old_id);
            }
            while order.len() >= HARD_MAX_ASKED
                && let Some((srv, old_id, _)) = order.pop_front()
            {
                remove_asked(asked, &srv, &old_id);
            }
        }
        let shared_id = SharedStr::new(id);
        match asked.entry(shared_id.clone()) {
            Entry::Vacant(slot) => {
                slot.insert(AskedPeers::One(server.clone()));
            }
            Entry::Occupied(mut slot) => slot.get_mut().push(server.clone()),
        }
        order.push_back((server.clone(), shared_id, *epoch));
        true
    }

    /// True when any recorded lookup belongs to `server` (or an equivalent peer per `same_peer`).
    pub fn has_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool {
        self.inner.try_borrow().is_ok_and(|inner| inner.asked.values().any(|peers| peers.any(|srv| same_peer(srv, server))))
    }

    /// Drops all recorded lookups belonging to `server` (or an equivalent peer per `same_peer`).
    pub fn forget_server(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) {
        let inner = self.inner.get_mut();
        inner.asked.retain(|_, peers| peers.retain(|srv| !same_peer(srv, server)));
        inner.order.retain(|(srv, _, _)| !same_peer(srv, server));
        shrink_lookups(inner);
    }

    /// Drops recorded lookups for servers rejected by `keep_server`, trims remaining lookups to
    /// `keep_session` plus up to `max_closed` most-recently-asked entries, and advances the epoch
    /// so previously dispatched lookups become eligible for cap eviction.
    pub fn prune_for(
        &self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_session: &dyn Fn(&str) -> bool,
        max_closed: usize,
    ) -> bool {
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            return false;
        };
        inner.epoch = inner.epoch.wrapping_add(1);
        let before = inner.order.len();
        if before == 0 {
            shrink_lookups(&mut inner);
            return false;
        }
        let LookupsInner { asked, order, .. } = &mut *inner;
        order.retain(|(srv, id, _)| {
            if keep_server(srv) {
                true
            } else {
                remove_asked(asked, srv, id);
                false
            }
        });
        let closed_count = order.iter().filter(|(_, id, _)| !keep_session(id.as_str())).count();
        if closed_count > max_closed {
            let mut drop_closed = closed_count - max_closed;
            order.retain(|(srv, id, _)| {
                if drop_closed > 0 && !keep_session(id.as_str()) {
                    drop_closed -= 1;
                    remove_asked(asked, srv, id);
                    false
                } else {
                    true
                }
            });
        }
        let changed = order.len() != before;
        shrink_lookups(&mut inner);
        changed
    }

    /// Clears recorded lookup state.
    pub fn clear(&mut self) {
        let inner = self.inner.get_mut();
        inner.asked.clear();
        inner.order.clear();
        shrink_lookups(inner);
    }

    /// Approximate heap bytes retained by the recorded session-lookup set and FIFO order queue,
    /// deduplicating shared `ServerKey` handles via `seen_bytes`.
    pub fn estimated_bytes(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        let Ok(inner) = self.inner.try_borrow() else {
            return 0;
        };
        let mut total = inner
            .asked
            .capacity()
            .saturating_mul(size_of::<SharedStr>() + size_of::<AskedPeers>() + 1)
            .saturating_add(inner.order.capacity().saturating_mul(size_of::<(ServerKey, SharedStr, u64)>()));
        for (id, peers) in &inner.asked {
            total = total
                .saturating_add(id.heap_bytes(seen_bytes))
                .saturating_add(peers.estimated_bytes(seen_bytes));
        }
        for (srv, id, _) in &inner.order {
            total = total
                .saturating_add(crate::bytes::server_key_bytes(srv, seen_bytes))
                .saturating_add(id.heap_bytes(seen_bytes));
        }
        total
    }
}

/// What session `id` is, as loaded or as the `@` search found it; one neither knows is
/// looked up once, and stays text if the server hasn't it either. The active session itself
/// and archived sessions keep their raw IDs (`session-ui-provider.tsx:186-192`).
pub fn session_ref_of(host: &dyn MentionsHost, id: &str) -> Option<SessionRef> {
    if host.active_session_id() == Some(id) {
        return None;
    }
    let server = host.server_key();
    let Some(info) = host
        .session_info(id)
        .or_else(|| host.mentions().found_session_matching(&server, id, |a, b| host.same_peer_key(a, b)))
    else {
        look_up_session(host, id);
        return None;
    };
    if info.is_archived() {
        return None;
    }
    let parent = info.parent.as_deref().map(|p| host.session_info(p).map(title_of).unwrap_or_default());
    let busy = host.is_session_live(id);
    Some(SessionRef { title: info.title.to_string(), parent, busy, updated: if busy { 0 } else { info.updated } })
}

fn look_up_session(host: &dyn MentionsHost, id: &str) {
    let server = host.server_key();
    let same = |a: &ServerKey, b: &ServerKey| host.same_peer_key(a, b);
    if !host.session_refs().mark_asked_on(
        &server,
        id,
        |old| host.session_info(old).is_some() || host.mentions().found_session_matching(&server, old, same).is_some(),
        same,
    ) {
        return;
    }
    host.send_request(Request::Lookup(id.to_owned()));
}

/// The session reference menu at the pointer (`SessionReferenceMenu`, anomalyco/opencode#63083):
/// Open Session (when not the active session), Copy Session ID, and Copy Session Title (when known
/// and unarchived).
pub fn open_session_chip_menu(host: &mut dyn MentionsHost, id: &str, press: PointerPress, tx: &mut Tx) {
    let is_current = host.active_session_id() == Some(id);
    let server = host.server_key();
    let title = host
        .session_info(id)
        .or_else(|| host.mentions().found_session_matching(&server, id, |a, b| host.same_peer_key(a, b)))
        .filter(|s| !s.is_archived())
        .map(|s| s.title.trim())
        .filter(|t| !t.is_empty())
        .map(str::to_owned);
    let mut items = Vec::with_capacity(3);
    if !is_current {
        items.push(ContextMenuItem { id: OPEN_SESSION, label: opencode_i18n::t!("session.reference.open"), icon: None });
    }
    items.push(ContextMenuItem { id: COPY_ID, label: opencode_i18n::t!("command.session.copyID"), icon: None });
    if title.is_some() {
        items.push(ContextMenuItem { id: COPY_TITLE, label: opencode_i18n::t!("session.reference.copyTitle"), icon: None });
    }
    let spec = ContextMenuSpec {
        label: opencode_i18n::t!("ui.message.moreActions"),
        min_width: 160.0,
        items,
    };
    let id = id.to_owned();
    tx.instant();
    host.open_context_menu(
        spec,
        press,
        tx,
        Box::new(move |host, picked, tx| match picked {
            Some(OPEN_SESSION) if host.same_peer_key(&host.server_key(), &server) => crate::open_mentioned(host, &id, tx),
            Some(COPY_ID) => {
                tx.copy(id.clone());
                host.toast_succeed(opencode_i18n::t!("common.copied").to_owned(), id);
            }
            Some(COPY_TITLE) => {
                if let Some(title) = title {
                    tx.copy(title.clone());
                    host.toast_succeed(opencode_i18n::t!("common.copied").to_owned(), title);
                }
            }
            _ => {}
        }),
    );
}
