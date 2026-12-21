//! Desktop taskbar summary projection, dirty-stamp slot (`TASKBAR_STAMP`), and `App` polling
//! helpers driving the pure [`Taskbar`] state machine.

#![cfg(not(target_arch = "wasm32"))]
#![forbid(unsafe_code)]

use std::cell::Cell;
use std::collections::{HashMap, HashSet};

use opencode_feature_windows::close;
use opencode_feature_windows::taskbar::{Effect, Event, Summary, Taskbar};
use opencode_kernel::Slot;
use opencode_kit::model::{Pending, SessionInfo};
use opencode_kit::servers::ServerKey;
use rune::{Tracked, WindowHandle};
use rustc_hash::FxHashSet;

use super::app_focused;
use crate::servers::runtime;
use crate::session::meta::status;
use crate::{App, TabStatus};

/// Monotonic input stamp covering every value read by `App::taskbar_summary`.
/// When identical to the last polled stamp, `summary` is unchanged so `Taskbar::step` is a no-op
/// (`focused`/`announced` only matter when `summary.waiting` increases; focus clearing is handled
/// by `App::taskbar_focused`).
#[derive(Clone, Copy, PartialEq, Eq)]
struct TaskbarStamp {
    tabs: u64,
    checkout: u64,
    sessions: (u64, u64),
    requests: u64,
    pending: u64,
    running: u64,
    working_jobs: u64,
    inboxes: u64,
    inbox_state: (u64, u64),
    permission_sent: u64,
    settings: u64,
    projects: u64,
    menus: u64,
    unread_gen: u64,
    prefs_gen: u64,
    plugin_badge: u32,
}

const ARCHIVE_INDEX_MIN: usize = 16;

static TASKBAR_STAMP: Slot<Cell<Option<TaskbarStamp>>> = Slot::new();

impl App {
    /// Every session tab in the window, on any server, as their avatars mark them: Desktop's
    /// `useWindowTabActivity` (opencode#65317) reads each tab on its own server. A tab on a server
    /// the window isn't checked out on counts as its mark was when the window last read it there.
    fn taskbar_summary(&self) -> Summary {
        let server = runtime::active(self);
        let tabs = Tracked::untracked(&self.tabs);
        let has_active_tabs = tabs.iter().any(|t| !t.is_draft() && t.server == *server);
        let mut attention_roots: FxHashSet<&str> = FxHashSet::default();
        let mut busy_roots: FxHashSet<&str> = FxHashSet::default();
        if has_active_tabs {
            let requests = Tracked::untracked(&self.requests);
            let pending = Tracked::untracked(&self.pending);
            if !requests.is_empty() {
                let permission_sent = self
                    .kernel
                    .slots
                    .untracked(&crate::permission::PERMISSION_SENT)
                    .for_server(server);
                let (mut pending_lookups, mut pending_by_id) = (0usize, None);
                for (session, id) in requests {
                    let (form, required) = status::lookup_pending_indexed(
                        pending,
                        id,
                        &mut pending_lookups,
                        &mut pending_by_id,
                        status::pending_kind_of,
                    )
                    .unwrap_or_else(|| (!id.starts_with("per"), false));
                    if !form && (permission_sent.busy(id) || (self.auto_accepts(session) && !required)) {
                        continue;
                    }
                    attention_roots.insert(self.root_of(session));
                }
            }
            for id in Tracked::untracked(&self.running) {
                busy_roots.insert(self.root_of(id));
            }
            for job in self.working_jobs_on(server) {
                busy_roots.insert(self.root_of(&job.session_id));
            }
            for (id, inbox) in Tracked::untracked(&self.inboxes) {
                if !inbox.items.is_empty() || inbox.compaction.is_some() {
                    busy_roots.insert(self.root_of(id));
                }
            }
            for p in pending {
                if matches!(p, Pending::Permission { .. }) {
                    busy_roots.insert(self.root_of(p.session()));
                }
            }
        }
        let archives = &self.sidebar_inbox.state_untracked().archives;
        let mut archive_sets: HashMap<&ServerKey, HashSet<&str>> = HashMap::new();
        let index_archives = tabs.len() > 1;
        let mut archived_in_cache = |srv: &ServerKey, id: &str| {
            if let Some(set) = archive_sets.get(srv) {
                return set.contains(id);
            }
            let Some((key, a)) = archives.get_key_value(srv) else {
                return false;
            };
            if index_archives && a.list.len() > ARCHIVE_INDEX_MIN {
                let set: HashSet<&str> = a.list.iter().map(|s| s.id.as_str()).collect();
                let hit = set.contains(id);
                archive_sets.insert(key, set);
                return hit;
            }
            a.list.iter().any(|s| s.id.as_str() == id)
        };
        let mut counted_active_roots: FxHashSet<&str> = FxHashSet::default();
        let mut sum = tabs.iter().filter(|t| !t.is_draft()).fold(Summary::default(), |mut sum, t| {
            let (active_root, mut attention, mut unread, busy, failed) = if t.server == *server {
                let info = self.session_untracked(&t.id);
                let root = self.root_of(&t.id);
                let root_info = if root == t.id.as_str() { info } else { self.session_untracked(root) };
                let archived = info
                    .map_or_else(|| archived_in_cache(server, &t.id), SessionInfo::is_archived)
                    || (root != t.id.as_str()
                        && root_info
                            .map_or_else(|| archived_in_cache(server, root), SessionInfo::is_archived));
                if archived {
                    return sum;
                }
                let attention = attention_roots.contains(root);
                let busy = !attention && busy_roots.contains(root);
                let (unread, failed) = if attention || busy {
                    (attention, false)
                } else {
                    root_info.map_or((false, false), |r| {
                        (self.session_unread(server, root), r.outcome_str() == Some("failed"))
                    })
                };
                (Some(root), attention, unread, busy, failed)
            } else {
                let archived = self.checkout.snap_archived(&t.server, &t.id).unwrap_or_else(|| {
                    archived_in_cache(&t.server, &t.id)
                        || self
                            .checkout
                            .snap_missing_root(&t.server, &t.id)
                            .is_some_and(|root| archived_in_cache(&t.server, root))
                });
                if archived {
                    return sum;
                }
                let (attention, unread, busy, failed) = match self.checkout.snap(&t.server, &t.id) {
                    Some(TabStatus::Busy) => (false, false, true, false),
                    Some(TabStatus::Attention) => (true, true, false, false),
                    Some(TabStatus::Unread) => (false, true, false, false),
                    Some(TabStatus::Failed) => (false, true, false, true),
                    None => (false, false, false, false),
                };
                (None, attention, unread, busy, failed)
            };
            let muted = crate::session_menu::preferences::muted(&t.server, &t.id)
                || active_root.is_some_and(|root| {
                    root != t.id.as_str() && crate::session_menu::preferences::muted(&t.server, root)
                });
            if muted {
                (attention, unread) = (false, false);
            }
            let ended = unread && !attention && !busy;
            let duplicate = (attention || ended)
                && active_root.is_some_and(|root| !counted_active_roots.insert(root));
            if !duplicate {
                sum.waiting += u32::from(attention);
                sum.unread += u32::from(ended);
                sum.failed |= ended && failed;
            }
            sum.busy |= busy;
            sum
        });
        sum.plugin_badge = crate::plugin_host::services::app_meta::plugin_badge_count();
        sum
    }

    fn taskbar_stamp(&self) -> TaskbarStamp {
        TaskbarStamp {
            tabs: Tracked::version(&self.tabs),
            checkout: self.checkout.version(),
            // `taskbar_summary` never reads `SessionInfo.cost`, so pure cost ticks keep the stamp warm.
            sessions: crate::session_cost::sessions_structural_version(self),
            requests: Tracked::version(&self.requests),
            pending: Tracked::version(&self.pending),
            running: Tracked::version(&self.running),
            working_jobs: self.kernel.slots.version(&crate::subagents::WORKING_JOBS),
            inboxes: Tracked::version(&self.inboxes),
            inbox_state: (
                Tracked::id(self.sidebar_inbox.state_tracked()),
                Tracked::version(self.sidebar_inbox.state_tracked()),
            ),
            permission_sent: self.kernel.slots.version(&crate::permission::PERMISSION_SENT),
            settings: Tracked::version(&self.settings),
            projects: Tracked::version(&self.projects),
            menus: self.kernel.slots.version(&crate::session_menu::MENUS),
            unread_gen: crate::session_menu::unread::current_generation(),
            prefs_gen: crate::session_menu::preferences::current_generation(),
            plugin_badge: crate::plugin_host::services::app_meta::plugin_badge_count(),
        }
    }

    /// Steps the window's taskbar machine and shows what it says.
    pub(super) fn poll_taskbar(&mut self) {
        if !matches!(self.checkout.boot, runtime::Boot::Ready) {
            return;
        }
        let stamp = self.taskbar_stamp();
        if self.kernel.slots.try_untracked(&TASKBAR_STAMP).and_then(Cell::get) == Some(stamp) {
            return;
        }
        let Some(handle) = close::handle(&self.window.id) else { return };
        let summary = self.taskbar_summary();
        let before_waiting = match self.window.taskbar {
            Taskbar::Blank => 0,
            Taskbar::Showing { summary, .. } => summary.waiting,
        };
        let (focused, announced) = if summary.waiting > before_waiting {
            let k = self.settings.notify;
            (app_focused(self), k.permissions && k.questions && crate::notifications::shows(self))
        } else {
            (false, false)
        };
        self.step_taskbar(&handle, Event::Polled { summary, focused, announced });
        if let Some(cell) = self.kernel.slots.try_untracked(&TASKBAR_STAMP) {
            cell.set(Some(stamp));
        } else {
            self.kernel.slots.get_or_default(&TASKBAR_STAMP).set(Some(stamp));
        }
    }

    /// The window came to the front.
    pub(crate) fn taskbar_focused(&mut self) {
        if let Some(handle) = close::handle(&self.window.id) {
            self.step_taskbar(&handle, Event::Focused);
        }
    }

    fn step_taskbar(&mut self, handle: &WindowHandle, event: Event) {
        let (next, effects) = self.window.taskbar.step(event);
        if self.window.taskbar != next {
            self.window.taskbar = next;
        }
        for effect in effects {
            match effect {
                Effect::Show(state) => handle.set_taskbar(state),
                Effect::Flash(on) => handle.flash(on),
            }
        }
    }
}
