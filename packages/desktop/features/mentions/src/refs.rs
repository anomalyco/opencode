//! Session ids named in replies and prompts (`session_view::session_chips`): what each stands
//! for, a quiet one-time lookup for one the window hasn't listed, and the chip's right-click menu.

use std::cell::RefCell;
use std::collections::{HashSet, VecDeque};

use opencode_kit::client::Request;
use opencode_kit::mention::SessionRef;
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

#[derive(Default)]
struct LookupsInner {
    asked: HashSet<String>,
    order: VecDeque<(String, u64)>,
    epoch: u64,
}

/// The ids asked about once (a row asks on every build, even after a miss), bounded in FIFO order.
#[derive(Default)]
pub struct Lookups {
    inner: RefCell<LookupsInner>,
}

impl Lookups {
    /// Marks `id` as looked up; returns `true` the first time `id` is seen.
    pub fn mark_asked(&self, id: &str) -> bool {
        self.mark_asked_with(id, |_| false)
    }

    /// Like [`Self::mark_asked`], reclaiming already-resolved entries and older-epoch entries
    /// before enforcing the soft cap so in-flight current-epoch lookups stay deduplicated.
    pub fn mark_asked_with(&self, id: &str, is_resolved: impl Fn(&str) -> bool) -> bool {
        let mut inner = self.inner.borrow_mut();
        if inner.asked.contains(id) {
            return false;
        }
        if inner.order.len() >= MAX_ASKED {
            let mut resolved = Vec::new();
            inner.order.retain(|(old, _)| {
                if is_resolved(old) {
                    resolved.push(old.clone());
                    false
                } else {
                    true
                }
            });
            for old in resolved {
                inner.asked.remove(&old);
            }
            let cur_epoch = inner.epoch;
            while inner.order.len() >= MAX_ASKED
                && inner.order.front().is_some_and(|(_, ep)| *ep < cur_epoch)
                && let Some((oldest, _)) = inner.order.pop_front()
            {
                inner.asked.remove(&oldest);
            }
            while inner.order.len() >= HARD_MAX_ASKED
                && let Some((oldest, _)) = inner.order.pop_front()
            {
                inner.asked.remove(&oldest);
            }
        }
        let owned = id.to_owned();
        let ep = inner.epoch;
        inner.asked.insert(owned.clone());
        inner.order.push_back((owned, ep));
        true
    }

    /// Prunes recorded lookups to `keep` sessions plus up to `max_closed` most-recently-asked IDs
    /// (and advances the epoch so previously dispatched lookups become eligible for cap eviction).
    pub fn prune(&self, keep: &dyn Fn(&str) -> bool, max_closed: usize) -> bool {
        let Ok(mut inner) = self.inner.try_borrow_mut() else {
            return false;
        };
        inner.epoch = inner.epoch.wrapping_add(1);
        let before = inner.asked.len();
        if before == 0 {
            if inner.asked.capacity() > 0 {
                inner.asked.shrink_to_fit();
            }
            if inner.order.capacity() > 0 {
                inner.order.shrink_to_fit();
            }
            return false;
        }
        let closed_count = inner.order.iter().filter(|(id, _)| !keep(id)).count();
        if closed_count > max_closed {
            let mut drop_closed = closed_count - max_closed;
            let mut removed = Vec::with_capacity(drop_closed);
            inner.order.retain(|(id, _)| {
                if drop_closed > 0 && !keep(id) {
                    drop_closed -= 1;
                    removed.push(id.clone());
                    false
                } else {
                    true
                }
            });
            for id in removed {
                inner.asked.remove(&id);
            }
        }
        if inner.asked.is_empty() {
            if inner.asked.capacity() > 0 { inner.asked.shrink_to_fit(); }
            if inner.order.capacity() > 0 { inner.order.shrink_to_fit(); }
        } else {
            if inner.asked.capacity() > inner.asked.len().max(16).saturating_mul(2) {
                let len = inner.asked.len();
                inner.asked.shrink_to(len);
            }
            if inner.order.capacity() > inner.order.len().max(16).saturating_mul(2) {
                inner.order.shrink_to_fit();
            }
        }
        inner.asked.len() != before
    }

    /// Clears recorded lookup state.
    pub fn clear(&mut self) {
        let inner = self.inner.get_mut();
        inner.asked.clear();
        inner.order.clear();
    }

    /// Approximate heap bytes retained by the recorded session-lookup set and FIFO order queue.
    pub fn estimated_bytes(&self) -> usize {
        let Ok(inner) = self.inner.try_borrow() else {
            return 0;
        };
        let mut total = inner
            .asked
            .capacity()
            .saturating_mul(size_of::<String>() + 1)
            .saturating_add(inner.order.capacity().saturating_mul(size_of::<(String, u64)>()));
        for id in &inner.asked {
            total = total.saturating_add(id.capacity());
        }
        for (id, _) in &inner.order {
            total = total.saturating_add(id.capacity());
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
    let Some(info) = host.session_info(id).or_else(|| host.mentions().found_session(&server, id)) else {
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
    if !host.session_refs().mark_asked_with(id, |old| {
        host.session_info(old).is_some() || host.mentions().found_session(&server, old).is_some()
    }) {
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
        .or_else(|| host.mentions().found_session(&server, id))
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
            Some(OPEN_SESSION) => crate::open_mentioned(host, &id, tx),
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
