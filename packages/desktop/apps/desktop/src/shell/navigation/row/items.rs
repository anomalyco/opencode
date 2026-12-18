//! What a session row draws from its session: the status mark, the project and the server's name.

use std::borrow::Cow;
use std::cell::RefCell;
use std::collections::VecDeque;

use opencode_kit::model::{Project, SessionInfo, SharedStr};
use opencode_ui::palette::Pal;
use rune::{El, TextStyle};
use rustc_hash::FxHashMap;

use super::super::view_model::{NavServer, SessionRow, Status};
use crate::App;

pub(super) const SUB_META: TextStyle = TextStyle::new(11.0, 440.0).lh(16.0);

/// Minimum archived slice length before building a cached `id -> index` map.
const ARCHIVED_INDEX_THRESHOLD: usize = 16;
/// Maximum number of per-window archived-session indexes retained on this thread.
const ARCHIVED_INDEX_CAP: usize = 4;

#[derive(Clone, Copy, PartialEq, Eq)]
struct ArchivedStamp {
    inbox: (u64, u64),
    ptr: usize,
    len: usize,
}

struct ArchivedIndex {
    stamp: ArchivedStamp,
    by_id: FxHashMap<SharedStr, usize>,
}

/// The sidebar's status dots (`status_dot`), so switching layouts keeps them.
pub(super) fn status_mark(p: &Pal, st: Status) -> Option<El> {
    use session_view::style::{DOT, Dot, status_dot};
    match st {
        // `ActivityRing`'s 14 (`navigation/row.tsx`).
        Status::Working => Some(session_view::style::activity_ring_sized(p, 14.0)),
        Status::Approval | Status::Question => Some(status_dot(p, Dot::Attention, DOT)),
        Status::Failed => Some(status_dot(p, Dot::Failed, DOT)),
        Status::Unread => Some(status_dot(p, Dot::Unread, DOT)),
        Status::Idle => None,
    }
}

/// Looks up `id` in `s.inbox_archived()` via a thread-local `id -> index` cache keyed on the
/// tracked `sidebar_inbox` cell `(id, version)` and slice `(ptr, len)`, avoiding repeated
/// `O(archived_sessions)` scans when rendering many archived rows without changing
/// `session_project`'s signature or reactive subscriptions.
fn archived_session<'a>(s: &'a App, id: &str) -> Option<&'a SessionInfo> {
    let archived = s.inbox_archived();
    if archived.len() < ARCHIVED_INDEX_THRESHOLD {
        return archived.iter().find(|a| a.id == id);
    }
    let state = s.sidebar_inbox.state_tracked();
    let stamp = ArchivedStamp {
        inbox: (rune::Tracked::id(state), rune::Tracked::version(state)),
        ptr: archived.as_ptr().addr(),
        len: archived.len(),
    };
    thread_local! {
        static CACHE: RefCell<VecDeque<ArchivedIndex>> = const { RefCell::new(VecDeque::new()) };
    }
    let idx = CACHE.with_borrow_mut(|entries| {
        if let Some(pos) = entries.iter().rposition(|e| e.stamp == stamp) {
            if pos + 1 != entries.len()
                && let Some(entry) = entries.remove(pos)
            {
                entries.push_back(entry);
            }
            return entries.back().and_then(|e| e.by_id.get(id).copied());
        }
        let recycled = if let Some(pos) = entries.iter().rposition(|e| e.stamp.inbox.0 == stamp.inbox.0) {
            entries.remove(pos)
        } else if entries.len() >= ARCHIVED_INDEX_CAP {
            entries.pop_front()
        } else {
            None
        };
        let mut entry = recycled.unwrap_or_else(|| ArchivedIndex {
            stamp,
            by_id: FxHashMap::default(),
        });
        entry.stamp = stamp;
        entry.by_id.clear();
        if entry.by_id.capacity() > stamp.len.saturating_mul(4) {
            entry.by_id.shrink_to(stamp.len);
        }
        entry.by_id.reserve(stamp.len);
        for (i, session) in archived.iter().enumerate() {
            entry.by_id.entry(session.id.clone()).or_insert(i);
        }
        let hit = entry.by_id.get(id).copied();
        entries.push_back(entry);
        hit
    });
    idx.and_then(|i| archived.get(i)).filter(|a| a.id == id)
}

pub(super) fn session_project<'a>(s: &'a App, sr: &SessionRow) -> Option<Cow<'a, Project>> {
    if sr.session.server != *crate::servers::runtime::active(s) {
        return s
            .checkout
            .parked_project_for_dir(&sr.session.server, sr.session.project_id.as_deref(), &sr.session.directory)
            .map(Cow::Owned);
    }
    if let Some(pid) = sr.session.project_id.as_deref().filter(|id| *id != "global")
        && let Some(proj) = s.project(pid)
    {
        return Some(Cow::Borrowed(proj));
    }
    if let Some(si) = s.session_untracked(&sr.session.id) {
        return s.project_for_session(si).map(Cow::Borrowed);
    }
    if let Some(si) = archived_session(s, &sr.session.id) {
        return s.project_for_session(si).map(Cow::Borrowed);
    }
    None
}

/// Resolves a session's server display label from the collected `NavServer` list, falling back to
/// `servers::registry::label_of` (which yields display name or stripped address;
/// `packages/app/src/shell/navigation/row.tsx:463`).
pub(super) fn server_name<'a>(s: &App, servers: &'a [NavServer], key: &opencode_kit::servers::ServerKey) -> Cow<'a, str> {
    servers
        .iter()
        .find(|srv| srv.key == *key && !srv.name.is_empty())
        .map_or_else(
            || Cow::Owned(crate::servers::registry::label_of(s, key)),
            |srv| Cow::Borrowed(srv.name.as_str()),
        )
}
