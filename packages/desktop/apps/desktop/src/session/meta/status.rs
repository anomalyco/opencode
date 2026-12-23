//! What every list shows for a session, from the one session store (`App::running`, `inboxes`,
//! `requests` and `pending`, and the sessions' read marks): Desktop's `sessionRequests`,
//! `sessionBusy` and `useSessionTabAvatarState` (`shell/layout/project-avatar-state.ts`). Tabs,
//! the palette, Home's rows and the Inbox all read it here.
//!
//! Pending permissions and forms load as Desktop's data store syncs them
//! (`session.permission.sync`, `session.form.sync`): each session's once per connection, for the
//! open session and what runs below it (`session/requests/model.ts`), an inactive tab whose family
//! runs (`tab-strip.tsx`) and a root that works, for the Inbox (promoting waiting working roots
//! to Needs attention reactively) and
//! for Home's rows, so a row waiting on a person shows its unread dot as Desktop's does. The
//! `permission.*` and `form.*` events keep them current (`session::events`).

use std::collections::HashMap;

use opencode_kit::client::Request;
use opencode_kit::model::{Pending, SessionInfo};
pub use opencode_runtime::machines::request_reads::RequestReads;
use opencode_runtime::machines::request_reads::{
    ReadEffect, ReadEvent, ReadKey, StatusPollCache, StatusPollStamp, read_key,
};
use rune::Tx;
use rustc_hash::{FxHashMap, FxHashSet};

use crate::{App, Route, Source};

/// A session's marks wherever it's listed (`useSessionTabAvatarState` for a root).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Marks {
    /// A permission or a form waits on a person somewhere in the family.
    pub attention: bool,
    /// Something in the family works, and nothing waits on a person.
    pub busy: bool,
    /// Waiting on a person, or finished since it was last read.
    pub unread: bool,
}

/// Single-pass per-root snapshot of waiting requests, busy families, and queued prompt counts across
/// `App::requests`, `pending`, `running`, and `inboxes`, turning `O(R · M)` list renders into
/// `O(R + M)` while preserving exact parity with `App::marks`, `family_requests`, `family_busy`,
/// and `family_queued`.
pub(crate) struct MarksSnapshot<'a> {
    app: &'a App,
    active_server: &'a opencode_kit::servers::ServerKey,
    requests_by_root: FxHashMap<&'a str, (Option<&'a str>, Option<&'a str>)>,
    busy_roots: FxHashSet<&'a str>,
    working_jobs: FxHashMap<&'a str, Option<i64>>,
    queued_by_root: FxHashMap<&'a str, usize>,
}

impl<'a> MarksSnapshot<'a> {
    pub(crate) fn family_requests(&self, root: &str) -> (Option<&'a str>, Option<&'a str>) {
        self.requests_by_root.get(root).copied().unwrap_or((None, None))
    }

    pub(crate) fn family_busy(&self, root: &str) -> bool {
        self.busy_roots.contains(root)
    }

    /// A running job can have no recorded start (`Some(None)`).
    pub(crate) fn working_job(&self, root: &str) -> Option<Option<i64>> {
        self.working_jobs.get(root).copied()
    }

    pub(crate) fn family_queued(&self, root: &str) -> usize {
        self.queued_by_root.get(root).copied().unwrap_or(0)
    }

    /// Exact parity with `App::marks(root_id)` in `O(1)` map lookups.
    pub(crate) fn marks_for_root(&self, root_id: &str) -> Marks {
        let (permission, form) = self.family_requests(root_id);
        let attention = permission.is_some() || form.is_some();
        let busy = !attention && (self.family_busy(root_id) || self.working_job(root_id).is_some() || self.app.run_expected(root_id));
        Marks {
            attention,
            busy,
            unread: attention
                || self.app.session_untracked(root_id).is_some_and(SessionInfo::unread)
                || crate::session_menu::unread::manual(self.app, self.active_server, root_id),
        }
    }

}

/// Missing starts arrive as zero. Keep the earliest known start across all matching jobs.
fn record_start(start: &mut Option<i64>, started: i64) {
    if started > 0 {
        *start = Some(start.map_or(started, |prev| prev.min(started)));
    }
}

/// Index each job once for its own row and its family's root.
pub(crate) fn working_starts<'a>(
    jobs: impl Iterator<Item = &'a opencode_kit::model::JobInfo>,
    root_of: impl Fn(&'a str) -> &'a str,
) -> FxHashMap<&'a str, Option<i64>> {
    let mut starts = FxHashMap::default();
    for job in jobs {
        let owner = job.session_id.as_str();
        for id in [owner, root_of(owner)] {
            record_start(starts.entry(id).or_insert(None), job.time.started);
        }
    }
    starts
}

fn apply_effects(s: &mut App, effects: Vec<ReadEffect>, mut tx: Option<&mut Tx>) {
    for effect in effects {
        match effect {
            ReadEffect::Fetch { session, directory, epoch } => {
                if let Source::Live { requests: Some(r), .. } = &*s.source {
                    r.send(Request::Pending { session, directory, epoch }).ok();
                }
            }
            ReadEffect::SyncWake { now, at } => {
                if let Some(tx) = tx.as_deref_mut() {
                    rune::Tracked::untracked(&s.request_reads).sync_wake(now, at, tx);
                }
            }
        }
    }
}

pub(crate) const PENDING_INDEX_MIN: usize = 8;
pub(crate) const PENDING_INDEX_LOOKUP: usize = 3;

#[inline]
pub(crate) fn pending_kind_of(p: &Pending) -> (bool, bool) {
    match p {
        Pending::Form { .. } => (true, false),
        Pending::Permission { required, .. } => (false, *required),
    }
}

/// Looks up `id` in `pending`, preserving first-match [`Iterator::find`] semantics and lazily
/// building a SipHash index on the 3rd lookup when `pending.len() > 8` (`0 B` otherwise).
pub(crate) fn lookup_pending_indexed<'a, V: Copy>(
    pending: &'a [Pending],
    id: &str,
    lookups: &mut usize,
    index: &mut Option<HashMap<&'a str, V>>,
    mut value: impl FnMut(&'a Pending) -> V,
) -> Option<V> {
    *lookups += 1;
    if *lookups == PENDING_INDEX_LOOKUP && pending.len() > PENDING_INDEX_MIN {
        let mut map = HashMap::with_capacity(pending.len());
        for p in pending {
            map.entry(p.id()).or_insert_with(|| value(p));
        }
        *index = Some(map);
    }
    match index.as_ref() {
        Some(map) => map.get(id).copied(),
        None => pending.iter().find(|p| p.id() == id).map(value),
    }
}

impl App {
    /// Pre-indexes per-root oldest waiting `(permission, form)` request ids, busy roots, and
    /// queued prompt counts in one linear pass over `running`, `inboxes`, `pending`, and `requests`.
    pub(crate) fn marks_snapshot(&self) -> MarksSnapshot<'_> {
        let active_server = crate::servers::runtime::active(self);
        let mut busy_roots = FxHashSet::default();
        for sid in &*self.running {
            busy_roots.insert(self.root_of(sid));
        }
        let mut queued_by_root: FxHashMap<&str, usize> = FxHashMap::default();
        for (sid, inbox) in &*self.inboxes {
            let resuming = crate::stop::resuming(inbox);
            let queued = inbox.queued().count();
            if resuming || queued > 0 {
                let root = self.root_of(sid);
                if resuming {
                    busy_roots.insert(root);
                }
                if queued > 0 {
                    *queued_by_root.entry(root).or_insert(0) += queued;
                }
            }
        }
        let pending = &*self.pending;
        let requests = &*self.requests;
        let mut pending_kind: Option<HashMap<&str, (bool, bool)>> =
            (!requests.is_empty() && pending.len() > PENDING_INDEX_MIN).then(|| HashMap::with_capacity(pending.len()));
        for p in pending {
            if matches!(p, Pending::Permission { .. }) {
                busy_roots.insert(self.root_of(p.session()));
            }
            if let Some(map) = pending_kind.as_mut() {
                map.entry(p.id()).or_insert_with(|| pending_kind_of(p));
            }
        }
        let mut requests_by_root: FxHashMap<&str, (Option<&str>, Option<&str>)> = FxHashMap::default();
        if !requests.is_empty() {
            let mut sent = None;
            for (session, id) in requests {
                let kind = pending_kind.as_ref().map_or_else(
                    || pending.iter().find(|p| p.id() == id.as_str()).map(pending_kind_of),
                    |map| map.get(id.as_str()).copied(),
                );
                let Some(form) = self.waiting_request_kind(session, id, kind, &mut sent) else {
                    continue;
                };
                let root = self.root_of(session);
                let entry = requests_by_root.entry(root).or_default();
                let slot = if form { &mut entry.1 } else { &mut entry.0 };
                self.keep_oldest_request(slot, id.as_str());
            }
        }
        let _ = self.kernel.slots.get(&crate::subagents::WORKING_JOBS);
        let working_jobs = working_starts(self.working_jobs_on(active_server), |id| self.root_of(id));
        MarksSnapshot { app: self, active_server, requests_by_root, busy_roots, working_jobs, queued_by_root }
    }

    /// List marks include detached work. Keep family_busy and session_busy about execution:
    /// MCP, browser lifetime and the composer rely on those semantics.
    pub(crate) fn working_job(&self, root: &str) -> Option<Option<i64>> {
        self.working_job_scoped(root, true)
    }

    fn working_job_scoped(&self, id: &str, family: bool) -> Option<Option<i64>> {
        let _ = self.kernel.slots.get(&crate::subagents::WORKING_JOBS);
        let mut found = None;
        for job in self.working_jobs_on(self.checkout.active_untracked()) {
            if job.session_id == id || (family && self.root_of(&job.session_id) == id) {
                record_start(found.get_or_insert(None), job.time.started);
            }
        }
        found
    }

    /// Both live menus and parked tab snapshots use this decision.
    pub(crate) fn session_unread(&self, server: &opencode_kit::servers::ServerKey, id: &str) -> bool {
        crate::session_menu::unread::manual(self, server, id) || self.session_untracked(id).is_some_and(|info| info.unread())
    }

    /// `id`'s marks, across its family.
    pub fn marks(&self, id: &str) -> Marks {
        self.marks_scoped(id, true)
    }

    /// `id`'s marks: across its family when `root` is true, or for its own work (and subtree
    /// requests) when `root` is false (`useSessionTabAvatarState`, `sessionStatus`,
    /// `project-session-row.tsx` `opencode#69978`).
    pub fn marks_scoped(&self, id: &str, root: bool) -> Marks {
        let (permission, form) = if root { self.family_requests(id) } else { self.subtree_requests(id) };
        let attention = permission.is_some() || form.is_some();
        let active = || if root { self.family_busy(id) } else { self.own_busy(id) };
        let busy = !attention && (active() || self.working_job_scoped(id, root).is_some() || self.run_expected(id));
        Marks {
            attention,
            busy,
            unread: attention || self.session_untracked(id).is_some_and(SessionInfo::unread) || crate::session_menu::unread::manual(self, crate::servers::runtime::active(self), id),
        }
    }

    /// Whether `id` itself runs, has a prompt or compaction waiting in its inbox, or holds a live
    /// permission request waiting on approval (`sessionBusy` when `root` is false).
    fn own_busy(&self, id: &str) -> bool {
        self.running.contains(id)
            || self.inbox_busy(id)
            || self.pending.iter().any(|p| matches!(p, Pending::Permission { .. }) && p.session() == id)
    }

    /// Whether anything in `root`'s family runs, has a prompt or compaction waiting in its inbox,
    /// or holds a live permission request waiting on approval (`sessionBusy`).
    pub fn family_busy(&self, root: &str) -> bool {
        self.has_live_family(root)
            || self.inboxes.iter().any(|(id, inbox)| crate::stop::resuming(inbox) && self.root_of(id) == root)
            || self.pending.iter().any(|p| matches!(p, Pending::Permission { .. }) && self.root_of(p.session()) == root)
    }

    /// Untracked set of root session IDs with active execution (running, resuming steer/compaction
    /// inbox work via [`crate::stop::resuming`], or a pending permission request), matching
    /// [`Self::family_busy`] without counting parked queued-only prompts as busy.
    pub(crate) fn busy_roots_untracked(&self) -> FxHashSet<&str> {
        let running = rune::Tracked::untracked(&self.running);
        let inboxes = rune::Tracked::untracked(&self.inboxes);
        let pending = rune::Tracked::untracked(&self.pending);
        if running.is_empty() && inboxes.is_empty() && pending.is_empty() {
            return FxHashSet::default();
        }
        let mut roots = FxHashSet::default();
        for id in running {
            roots.insert(self.root_of(id));
        }
        for (id, inbox) in inboxes {
            if crate::stop::resuming(inbox) {
                roots.insert(self.root_of(id));
            }
        }
        for p in pending {
            if matches!(p, Pending::Permission { .. }) {
                roots.insert(self.root_of(p.session()));
            }
        }
        roots
    }

    /// Ordinary queued prompts stay parked after interrupt (packages/core/src/session/execution.ts).
    pub(crate) fn family_queued(&self, root: &str) -> usize {
        self.inboxes.iter().filter(|(id, _)| self.root_of(id) == root).map(|(_, i)| i.queued().count()).sum()
    }

    /// Current server activity, excluding historical busy times and queued but inactive work.
    pub(crate) fn has_live_family(&self, root: &str) -> bool {
        self.running.iter().any(|id| self.root_of(id) == root)
    }

    /// Whether any direct child session of `session_id` is currently running (`hasRunningChild` in
    /// `packages/app/src/shell/notifications/notification.tsx:33-43`): only direct children count
    /// (a grandchild reports to its own parent, and running shells do not count).
    pub(crate) fn has_running_child(&self, session_id: &str) -> bool {
        self.running
            .iter()
            .any(|c| c != session_id && self.session_untracked(c).and_then(|s| s.parent.as_deref()) == Some(session_id))
    }

    /// The permission and the form waiting on a person anywhere in `root`'s family, by request
    /// id (`sessionPermissionRequest`, `sessionFormRequest`). A permission with a reply on its way,
    /// or one auto-accept answers, doesn't wait (`needsUser`).
    pub fn family_requests(&self, root: &str) -> (Option<&str>, Option<&str>) {
        self.requests_matching(|session| self.root_of(session) == root)
    }

    /// The permission and the form waiting on a person in `id`'s own subtree (itself and its
    /// descendants, `sessionRequests(..., root: false)`).
    fn subtree_requests(&self, id: &str) -> (Option<&str>, Option<&str>) {
        self.requests_matching(|session| self.descends(session, id))
    }

    /// Classifies a `(session, id)` entry from `self.requests`: returns `Some(is_form)` when the
    /// request still waits on a person, or `None` when a permission reply is already in flight or
    /// auto-accept answers it (`project-avatar-state.ts:66`, `opencode#67687`).
    fn waiting_request_kind<'a>(
        &'a self,
        session: &str,
        id: &str,
        kind: Option<(bool, bool)>,
        sent: &mut Option<&'a crate::permission::Sent>,
    ) -> Option<bool> {
        let (form, required) = kind.unwrap_or_else(|| (!id.starts_with("per"), false));
        if !form {
            let perm_sent = sent.get_or_insert_with(|| {
                self.kernel
                    .slots
                    .get(&crate::permission::PERMISSION_SENT)
                    .for_server(self.checkout.active_untracked())
            });
            if perm_sent.busy(id) || (self.auto_accepts(session) && !required) {
                return None;
            }
        }
        Some(form)
    }

    /// Retains the oldest waiting request id in `slot` so a row's age doesn't depend on set order.
    fn keep_oldest_request<'a>(&self, slot: &mut Option<&'a str>, id: &'a str) {
        if slot.is_none_or(|have| {
            let asked = &self.sidebar_inbox.asked;
            let a = asked.get(id).copied().unwrap_or(i64::MAX);
            let b = asked.get(have).copied().unwrap_or(i64::MAX);
            (a, id) < (b, have)
        }) {
            *slot = Some(id);
        }
    }

    fn requests_matching(&self, matches: impl Fn(&str) -> bool) -> (Option<&str>, Option<&str>) {
        let mut found: (Option<&str>, Option<&str>) = (None, None);
        let mut sent = None;
        let mut pending_slice = None;
        let mut pending_kind = None;
        let mut matched = 0usize;
        for (session, id) in &*self.requests {
            if !matches(session) {
                continue;
            }
            let pending = *pending_slice.get_or_insert_with(|| self.pending.as_slice());
            let kind = lookup_pending_indexed(pending, id, &mut matched, &mut pending_kind, pending_kind_of);
            let Some(form) = self.waiting_request_kind(session, id, kind, &mut sent) else {
                continue;
            };
            let slot = if form { &mut found.1 } else { &mut found.0 };
            self.keep_oldest_request(slot, id.as_str());
        }
        found
    }

    /// Every session id that may currently hold a pending permission or form: running sessions,
    /// working job owners and sessions with cached permissions/forms (so reconnect clears requests answered while
    /// offline without booting cold idle subagent locations; `UP-115` `#65120`).
    fn request_candidates(&self) -> impl Iterator<Item = &str> {
        self.running
            .iter()
            .map(String::as_str)
            .chain(self.requests.iter().map(|(s, _)| s.as_str()))
            .chain(self.pending.iter().map(Pending::session))
            .chain(self.working_jobs_on(self.checkout.active_untracked()).map(|job| job.session_id.as_str()))
    }

    /// Unique session ids in `ancestor`'s subtree that may hold a permission or form (plus
    /// `ancestor` itself when `include_ancestor` is true).
    pub(crate) fn family_request_ids(&self, ancestor: &str, include_ancestor: bool) -> Vec<String> {
        let mut ids: Vec<&str> =
            self.request_candidates().filter(|sid| *sid != ancestor && self.descends(sid, ancestor)).collect();
        if include_ancestor || self.request_candidates().any(|sid| sid == ancestor) {
            ids.push(ancestor);
        }
        owned_unique(ids)
    }

    /// Session ids whose pending requests the Inbox reads so waiting runs promote reactively from
    /// Working to Needs attention: each working or request-holding root plus every running or
    /// request-holding descendant (`inbox-model.ts:278-287`, `UP-115`).
    pub(crate) fn inbox_request_ids(&self) -> Vec<String> {
        let mut ids: Vec<&str> = Vec::new();
        for sid in self.request_candidates() {
            let root = self.root_of(sid);
            if self.session(root).is_some_and(|i| i.parent.is_none()) {
                ids.push(root);
                ids.push(sid);
            }
        }
        owned_unique(ids)
    }

    /// Reads `id`'s open permissions and forms, once per connection (retrying transient errors).
    pub(crate) fn read_requests(&mut self, id: &str) {
        if id == "global" {
            self.read_global_forms(None);
            return;
        }
        if !matches!(&*self.source, Source::Live { requests: Some(_), .. }) || self.request_reads.is_read_or_active(id) {
            return;
        }
        let effects = self.request_reads.step(ReadEvent::ReadNow { session: id.to_owned(), directory: None });
        apply_effects(self, effects, None);
    }

    /// Reads open global forms (`GET /api/form?location[directory]=…`, `sessionID == "global"`)
    /// for `directory` once per connection (retrying transient errors;
    /// `packages/client/src/solid/data.ts:2320-2352`).
    pub(crate) fn read_global_forms(&mut self, directory: Option<&str>) {
        let dir = directory.filter(|d| !d.is_empty());
        if !matches!(&*self.source, Source::Live { requests: Some(_), .. })
            || self.request_reads.is_global_read_or_active(dir)
        {
            return;
        }
        let effects = self.request_reads.step(ReadEvent::ReadNow {
            session: "global".to_owned(),
            directory: dir.map(str::to_owned),
        });
        apply_effects(self, effects, None);
    }

    /// Re-reads `id`'s open permissions and forms from the server even if already read on this
    /// connection, pruning stale requests that the server dropped without a settled SSE event.
    pub(crate) fn reread_requests(&mut self, id: &str) {
        if !matches!(&*self.source, Source::Live { requests: Some(_), .. }) {
            return;
        }
        let effects = self.request_reads.step(ReadEvent::Reread { session: id.to_owned(), directory: None });
        apply_effects(self, effects, None);
    }

    /// Settles an in-flight `Request::Pending` reply: marks `Read` on success or schedules
    /// exponential-backoff retry on a transient error.
    pub(crate) fn settle_pending(&mut self, session: &str, directory: Option<&str>, epoch: u64, failed: bool, tx: &mut Tx) {
        let now = *self.clock;
        let effects = self.request_reads.step(ReadEvent::Settled {
            session: session.to_owned(),
            directory: directory.filter(|d| !d.is_empty()).map(str::to_owned),
            epoch,
            failed,
            now,
        });
        apply_effects(self, effects, Some(tx));
    }

    /// The open session's whole family (`root_of(id)`, `id`, and every running or request-holding
    /// sibling/descendant) so viewing a child sub-agent session also recovers parent and sibling
    /// permissions/forms on reconnect (`pending_for` displays the full `root_of` family).
    pub(crate) fn read_open_requests(&mut self, id: &str) {
        let root = self.root_of(id).to_owned();
        let mut ids = self.family_request_ids(&root, true);
        if id != root && !ids.iter().any(|s| s == id) {
            ids.push(id.to_owned());
        }
        for sid in ids {
            self.read_requests(&sid);
        }
    }

    /// The connection dropped: every session's requests read again when next shown.
    pub(crate) fn forget_request_reads(&mut self) {
        let _ = self.request_reads.step(ReadEvent::Reset);
    }
}

fn needs_inbox_requests(s: &App) -> bool {
    rune::Tracked::untracked(&s.settings).new_navigation.recent_list()
}

fn active_tab_settled(s: &App, open_id: Option<&str>) -> bool {
    if crate::reconnect::down(s) || !rune::Tracked::untracked(&s.stops).active_sync.synced() {
        return false;
    }
    open_id.is_none_or(|id| {
        // Check `request_reads` first (zero-alloc) so unsettled tabs skip the page-queue lock.
        // Call `is_fetching_newest` directly rather than caching it or gating on
        // `has_in_flight_work`: `SharedQueue` mutates outside `StatusPollStamp`, and
        // `PageFlight` can drop before `Queue::active` clears on a duplicate `early::claim` or
        // worker panic unwind.
        rune::Tracked::untracked(&s.request_reads).is_settled(id)
            && !rune::Tracked::untracked(&s.pages).is_fetching_newest(id)
    })
}

/// Non-swapping O(1) tri-state readiness probe for parked servers (`session_status::poll`),
/// respecting both `poll_stamp` changes and future retry/pacer deadlines (never bypassing timers).
#[allow(clippy::too_many_arguments)]
pub(crate) fn parked_readiness(
    s: &App,
    key: &opencode_kit::servers::ServerKey,
    source: &Source,
    rr: &RequestReads,
    cells: &crate::windows::peer::ParkedVaultCells,
    source_cell: (u64, u64),
    rr_cell: (u64, u64),
    now: f64,
    now_inst: rune::time::Instant,
) -> crate::tick::ParkedReadiness {
    use crate::tick::ParkedReadiness;
    if !matches!(source, Source::Live { requests: Some(_), .. }) {
        return ParkedReadiness::Idle;
    }
    let settled = crate::reconnect::link_of(s, key.as_str()) == opencode_kit::servers::link::Link::Online && cells.synced;
    let (sessions_id, sessions_ver) =
        crate::session_cost::sessions_lineage_version_for(s, cells.sessions.0, cells.sessions.1);
    let flags = u8::from(needs_inbox_requests(s)) | (u8::from(settled) << 1);
    let stamp: StatusPollStamp = (
        [
            sessions_ver, cells.running.1, cells.requests.1, cells.pending.1,
            rune::Tracked::version(&s.tabs), rune::Tracked::version(&s.route),
            source_cell.1, rr_cell.1, rune::Tracked::version(&s.queue.starts), cells.stops.1,
            s.working_jobs_version(key),
        ],
        [
            sessions_id, cells.running.0, cells.requests.0, cells.pending.0,
            rune::Tracked::id(&s.tabs), rune::Tracked::id(&s.route),
            source_cell.0, rr_cell.0, rune::Tracked::id(&s.queue.starts),
        ],
        flags,
        s.settings_open(),
    );
    let Some(cached) = rr.poll_stamp.get().filter(|c| c.stamp == stamp) else {
        return ParkedReadiness::ReadyNow;
    };
    if settled && let Some(due) = cached.next_due {
        return ParkedReadiness::from_clock_due(due, now, now_inst);
    }
    ParkedReadiness::Idle
}

/// Starts the reads the shown tabs and the Inbox's working roots are due. True on a change.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !matches!(*s.source, Source::Live { requests: Some(_), .. }) {
        rune::Tracked::untracked(&s.request_reads).sync_wake(now, None, tx);
        return false;
    }
    let stamp_of = |s: &App, deferring: bool, settled: bool| -> StatusPollStamp {
        let (sessions_id, sessions_ver) = crate::session_cost::sessions_lineage_version(s);
        let flags = u8::from(needs_inbox_requests(s))
            | (u8::from(settled) << 1)
            | (u8::from(deferring) << 2);
        (
            [
                sessions_ver,
                rune::Tracked::version(&s.running),
                rune::Tracked::version(&s.requests),
                rune::Tracked::version(&s.pending),
                rune::Tracked::version(&s.tabs),
                rune::Tracked::version(&s.route),
                rune::Tracked::version(&s.source),
                rune::Tracked::version(&s.request_reads),
                rune::Tracked::version(&s.queue.starts),
                rune::Tracked::version(&s.stops),
                s.working_jobs_version(s.checkout.active_untracked()),
            ],
            [
                sessions_id,
                rune::Tracked::id(&s.running),
                rune::Tracked::id(&s.requests),
                rune::Tracked::id(&s.pending),
                rune::Tracked::id(&s.tabs),
                rune::Tracked::id(&s.route),
                rune::Tracked::id(&s.source),
                rune::Tracked::id(&s.request_reads),
                rune::Tracked::id(&s.queue.starts),
            ],
            flags,
            s.settings_open(),
        )
    };
    let deferring = {
        let active_srv = crate::servers::runtime::active(s);
        let active_open = match &*s.route {
            Route::Session { id, server } if server == active_srv && !s.queue.starts.has(id) => Some(id.as_str()),
            _ => None,
        };
        let deferring = active_open.is_some_and(|id| {
            crate::session::meta::open::is_side_effects_armed(s, active_srv, id)
        });
        if let Some(cached) = rune::Tracked::untracked(&s.request_reads).poll_stamp.get() {
            let cached_settled = (cached.stamp.2 & (1 << 1)) != 0;
            // Verify the due timer and tracked stamp before `active_tab_settled` so cache misses
            // skip it; `reconnect::down` and `Pages::is_fetching_newest` sit outside
            // `StatusPollStamp` and can flip without bumping tracked cells, so re-check `settled`
            // on a matching stamp instead of assuming `cached_settled`.
            if (!cached_settled || cached.next_due.is_none_or(|at| now + 1e-9 < at))
                && cached.stamp == stamp_of(s, deferring, cached_settled)
                && (!deferring && active_tab_settled(s, active_open)) == cached_settled
            {
                return false;
            }
        }
        deferring
    };
    let active_srv = crate::servers::runtime::active(s).clone();
    let active_open = match &*s.route {
        Route::Session { id, server } if *server == active_srv && !s.queue.starts.has(id) => Some(id.clone()),
        _ => None,
    };
    // Active tab goes immediately (`P0`), ahead of all background tab sync, unless rapid-repeat
    // route side effects are still coalescing for this intermediate tab.
    if !deferring
        && let Some(open_id) = active_open.as_deref()
    {
        s.read_open_requests(open_id);
        // Sync location-scoped global forms only for open sessions with a known directory
        // (`packages/app/src/session/requests/model.ts:94-99`).
        if let Some(dir) = s.session(open_id).map(|i| i.directory.clone()).filter(|d| !d.is_empty()) {
            s.read_global_forms(Some(&dir));
        }
    }
    // Hold background tabs until `ActiveSync` and the active tab's page + pending reads settle,
    // then stagger strictly in priority order: visible split -> MRU -> rest.
    let after_settled = !deferring && active_tab_settled(s, active_open.as_deref());
    if after_settled {
        let mut keys: Vec<ReadKey> = Vec::new();
        let mut push = |key: ReadKey| {
            if !keys.contains(&key) {
                keys.push(key);
            }
        };
        {
            let rr = rune::Tracked::untracked(&s.request_reads);
            // Bucket each unread candidate under every ancestor within `descends`'s 32-hop depth
            // bound so both root tabs and non-root child tabs match `family_request_ids` exactly.
            let mut by_ancestor: FxHashMap<&str, Vec<&str>> = FxHashMap::default();
            for sid in s.request_candidates() {
                if !rr.is_read_or_active(sid) {
                    for anc in s.ancestors(sid).take(32) {
                        by_ancestor.entry(anc).or_default().push(sid);
                    }
                }
            }
            if !by_ancestor.is_empty() {
                let shown = active_open.as_deref().map(|id| s.root_of(id));
                let ordered = crate::shell::tab_hibernate::ordered_tabs(s, &active_srv);
                for tab_id in ordered.iter().filter(|id| shown != Some(id.as_str())) {
                    if let Some(cands) = by_ancestor.remove(tab_id.as_str()) {
                        for sid in owned_unique(cands) {
                            push(ReadKey(sid, None));
                        }
                    }
                }
            }
        }
        if needs_inbox_requests(s) || s.settings_open() {
            let rr = rune::Tracked::untracked(&s.request_reads);
            for sid in s.inbox_request_ids() {
                if !rr.is_read_or_active(&sid) {
                    push(ReadKey(sid, None));
                }
            }
        }
        let rr = rune::Tracked::untracked(&s.request_reads);
        for p in &*s.pending {
            if !rr.is_key_read_or_active(p.session(), p.directory()) {
                push(read_key(p.session(), p.directory()));
            }
        }
        for (sid, _) in &*s.requests {
            if sid != "global" && !rr.is_read_or_active(sid) {
                push(ReadKey(sid.clone(), None));
            }
        }
        if !keys.is_empty() || rune::Tracked::untracked(&s.request_reads).has_due_timer(now) {
            let effects = s.request_reads.step(ReadEvent::SyncTabs { keys, now });
            apply_effects(s, effects, Some(tx));
        } else {
            let rr = rune::Tracked::untracked(&s.request_reads);
            rr.sync_wake(now, rr.next_wake_due(now), tx);
        }
    } else {
        rune::Tracked::untracked(&s.request_reads).sync_wake(now, None, tx);
    }
    let rr = rune::Tracked::untracked(&s.request_reads);
    let final_settled = !deferring && active_tab_settled(s, active_open.as_deref());
    let cache = (!(final_settled && rr.has_due_timer(now))).then(|| StatusPollCache {
        stamp: stamp_of(s, deferring, final_settled),
        next_due: final_settled.then(|| rr.next_wake_due(now)).flatten(),
    });
    rr.poll_stamp.set(cache);
    false
}

/// Sorted, deduplicated owned copies of `ids`. Sorting and deduplicating the borrowed `&str`s
/// first (same `Ord` as `String`; equal `&str`s are indistinguishable, so the unstable sort's
/// result is deterministic) allocates one `String` per unique id instead of one per candidate.
fn owned_unique(mut ids: Vec<&str>) -> Vec<String> {
    ids.sort_unstable();
    ids.dedup();
    ids.into_iter().map(str::to_owned).collect()
}
