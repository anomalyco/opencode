//! What every list shows for a session, from the one session store (`App::running`, `inboxes`,
//! `requests` and `pending`, and the sessions' read marks): Desktop's `sessionRequests`,
//! `sessionBusy` and `useSessionTabAvatarState` (`shell/layout/project-avatar-state.ts`). Tabs,
//! the palette, Home's rows and the Inbox all read it here.
//!
//! Pending permissions and forms load as Desktop's data store syncs them
//! (`session.permission.sync`, `session.form.sync`): each session's once per connection, for the
//! open session and what runs below it (`session/requests/model.ts`), an inactive tab whose family
//! runs (`tab-strip.tsx`) and a root that works, for the Inbox (`inbox-settle-machine.ts`) and
//! for Home's rows, so a row waiting on a person shows its unread dot as Desktop's does. The
//! `permission.*` and `form.*` events keep them current (`session::events`).

use std::collections::hash_map::Entry;
use std::time::Duration;

use opencode_kit::client::Request;
use rustc_hash::FxHashMap;
use opencode_kit::model::{Pending, SessionInfo};
use rune::Tx;

use crate::layout_state::TabLayout;
use crate::{App, Route, Source};

/// Response-gated spacing between background pending reads (`25 ms` after an answer, `500 ms`
/// drain backoff after a transient failure).
const BG_STEP: f64 = 0.025;
const BG_DRAIN_BACKOFF: f64 = 0.5;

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

/// Retry backoff for a failed `/permission` or `/form` GET: 1 s doubling up to 30 s.
const RETRY_BASE: f64 = 1.0;
const RETRY_MAX: f64 = 30.0;

/// Per-session pending-request fetch state on the current connection (absence means unread).
#[derive(Clone, Copy, Debug, PartialEq)]
enum SessionRead {
    /// Inactive candidate queued by reconnect priority `rank` (lower = higher priority).
    Queued { rank: usize },
    /// A `Request::Pending` fetch stamped with `epoch` is currently in flight.
    InFlight { epoch: u64, attempts: u32 },
    /// A prior fetch failed transiently; retry at `at` (`App::clock`).
    Retry { at: f64, attempts: u32 },
    /// Both permission and form reads succeeded on this connection.
    Read,
}

/// Explicit pacer gating background `Request::Pending` reads one at a time on response.
#[derive(Clone, Debug, Default, PartialEq)]
enum BgPacer {
    #[default]
    Idle,
    InFlight(ReadKey),
    Pause { until: f64 },
}

type ReadKey = (String, Option<String>);

fn read_key(session: &str, directory: Option<&str>) -> ReadKey {
    let dir = (session == "global")
        .then(|| directory.filter(|d| !d.is_empty()).map(str::to_owned))
        .flatten();
    (session.to_owned(), dir)
}

enum ReadEvent {
    /// Request a session's pending permissions and forms (or global forms for `directory`) immediately.
    ReadNow { session: String, directory: Option<String> },
    /// Re-fetch a session's pending permissions and forms even when already read on this
    /// connection (e.g. after execution ends, since server interrupt drops pending permissions
    /// without emitting `permission.replied`).
    Reread { session: String, directory: Option<String> },
    /// Reconcile prioritized background keys and advance the response-gated pacer / retry timers.
    SyncTabs { keys: Vec<ReadKey>, now: f64 },
    /// A `Request::Pending` reply arrived for `session` at `epoch`.
    Settled { session: String, directory: Option<String>, epoch: u64, failed: bool, now: f64 },
    /// Connection dropped: forget all read marks and pending schedules.
    Reset,
}

enum ReadEffect {
    Fetch { session: String, directory: Option<String>, epoch: u64 },
    WakeAfter(Duration),
}

/// Which sessions' pending requests this connection has read (`sync.run`'s done keys), the
/// tabs waiting out their response-gated stagger or retry backoff, and SSE arrival epochs.
type StatusPollStamp = ([u64; 10], [u64; 9], u8, bool);

#[derive(Default)]
pub struct RequestReads {
    sessions: FxHashMap<ReadKey, SessionRead>,
    pacer: BgPacer,
    /// Strictly monotonic across reconnects: bumped on every fetch dispatch, SSE request arrival,
    /// and connection reset.
    epoch: u64,
    /// `epoch` at the most recent `Reset`; any `Incoming::Pending` with `epoch <= reset_epoch`
    /// predates the reconnect and is ignored.
    reset_epoch: u64,
    /// `request_id -> epoch` when `permission.asked` / `form.created` arrived over SSE.
    sse_seen: FxHashMap<String, u64>,
    /// Per-window short-circuit stamp for [`poll`] so multi-window `App` instances never alias.
    poll_stamp: std::cell::Cell<Option<StatusPollStamp>>,
}

impl RequestReads {
    fn next_epoch(&mut self) -> u64 {
        self.epoch += 1;
        self.epoch
    }

    fn is_key_read_or_active(&self, key: &ReadKey) -> bool {
        matches!(self.sessions.get(key), Some(SessionRead::Read | SessionRead::InFlight { .. } | SessionRead::Retry { .. }))
    }

    fn is_read_or_active(&self, id: &str) -> bool {
        self.is_key_read_or_active(&(id.to_owned(), None))
    }

    fn is_settled(&self, id: &str) -> bool {
        matches!(self.sessions.get(&(id.to_owned(), None)), Some(SessionRead::Read | SessionRead::Retry { .. }))
    }

    fn is_global_read_or_active(&self, directory: Option<&str>) -> bool {
        self.is_key_read_or_active(&read_key("global", directory))
    }

    fn has_timers(&self) -> bool {
        self.sessions.values().any(|s| matches!(s, SessionRead::Retry { .. }))
            || (matches!(self.pacer, BgPacer::Pause { .. })
                && self.sessions.values().any(|s| matches!(s, SessionRead::Queued { .. })))
    }

    /// Earliest pending retry backoff or pacer pause deadline (`None` when no timers are armed).
    pub(crate) fn next_timer_due(&self) -> Option<f64> {
        let mut earliest: Option<f64> = None;
        let mut has_queued = false;
        for s in self.sessions.values() {
            match *s {
                SessionRead::Retry { at, .. } => earliest = Some(earliest.map_or(at, |e| e.min(at))),
                SessionRead::Queued { .. } => has_queued = true,
                SessionRead::InFlight { .. } | SessionRead::Read => {}
            }
        }
        if has_queued && let BgPacer::Pause { until } = self.pacer {
            earliest = Some(earliest.map_or(until, |e| e.min(until)));
        }
        earliest
    }

    /// Stamps an SSE `permission.asked` / `form.created` arrival after every already-dispatched
    /// fetch epoch so an in-flight GET cannot prune the live request.
    pub(crate) fn note_sse(&mut self, request_id: &str) {
        let ep = self.next_epoch();
        self.sse_seen.insert(request_id.to_owned(), ep);
    }

    pub(crate) fn forget_sse(&mut self, request_id: &str) {
        self.sse_seen.remove(request_id);
    }

    /// True if `request_id` arrived via SSE strictly after `fetch_epoch` was dispatched.
    pub(crate) fn arrived_after(&self, request_id: &str, fetch_epoch: u64) -> bool {
        self.sse_seen.get(request_id).is_some_and(|&ep| ep > fetch_epoch)
    }

    /// True if `Incoming::Pending { session, directory, epoch, .. }` predates a reconnect or a newer fetch.
    pub(crate) fn is_stale(&self, session: &str, directory: Option<&str>, epoch: u64) -> bool {
        if epoch <= self.reset_epoch {
            return true;
        }
        let key = read_key(session, directory);
        matches!(self.sessions.get(&key), Some(SessionRead::InFlight { epoch: cur, .. }) if *cur > epoch)
    }

    fn step(&mut self, event: ReadEvent) -> Vec<ReadEffect> {
        match event {
            ReadEvent::ReadNow { session, directory } => {
                let key = read_key(&session, directory.as_deref());
                let entry = self.sessions.entry(key);
                let attempts = match &entry {
                    Entry::Occupied(e) => match *e.get() {
                        SessionRead::Read | SessionRead::InFlight { .. } => return Vec::new(),
                        SessionRead::Retry { attempts, .. } => attempts,
                        SessionRead::Queued { .. } => 0,
                    },
                    Entry::Vacant(_) => 0,
                };
                self.epoch += 1;
                let epoch = self.epoch;
                let (session, directory) = entry.key().clone();
                let next = SessionRead::InFlight { epoch, attempts };
                match entry {
                    Entry::Occupied(mut e) => {
                        e.insert(next);
                    }
                    Entry::Vacant(v) => {
                        v.insert(next);
                    }
                }
                vec![ReadEffect::Fetch { session, directory, epoch }]
            }
            ReadEvent::Reread { session, directory } => {
                let key = read_key(&session, directory.as_deref());
                let entry = self.sessions.entry(key);
                let attempts = match &entry {
                    Entry::Occupied(e) => match *e.get() {
                        SessionRead::Retry { attempts, .. } => attempts,
                        _ => 0,
                    },
                    Entry::Vacant(_) => 0,
                };
                self.epoch += 1;
                let epoch = self.epoch;
                let (session, directory) = entry.key().clone();
                let next = SessionRead::InFlight { epoch, attempts };
                match entry {
                    Entry::Occupied(mut e) => {
                        e.insert(next);
                    }
                    Entry::Vacant(v) => {
                        v.insert(next);
                    }
                }
                vec![ReadEffect::Fetch { session, directory, epoch }]
            }
            ReadEvent::SyncTabs { keys, now } => {
                self.sessions.retain(|key, state| {
                    !matches!(state, SessionRead::Queued { .. }) || keys.contains(key)
                });
                for (rank, key) in keys.into_iter().enumerate() {
                    match self.sessions.entry(key) {
                        Entry::Occupied(mut e) => {
                            if let SessionRead::Queued { rank: cur } = e.get_mut() {
                                *cur = rank;
                            }
                        }
                        Entry::Vacant(v) => {
                            v.insert(SessionRead::Queued { rank });
                        }
                    }
                }
                let pacer_open = match &self.pacer {
                    BgPacer::Idle => true,
                    BgPacer::InFlight(key) => !matches!(self.sessions.get(key), Some(SessionRead::InFlight { .. })),
                    BgPacer::Pause { until } => *until <= now + 1e-9,
                };
                let mut effects = Vec::new();
                if pacer_open {
                    let due_retry = self
                        .sessions
                        .iter()
                        .filter_map(|(k, s)| match *s {
                            SessionRead::Retry { at, attempts } if at <= now + 1e-9 => Some((at, k.clone(), attempts)),
                            _ => None,
                        })
                        .min_by(|a, b| a.0.total_cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
                        .map(|(_, k, a)| (k, a));
                    let next_pick = due_retry.or_else(|| {
                        self.sessions
                            .iter()
                            .filter_map(|(k, s)| match *s {
                                SessionRead::Queued { rank } => Some((rank, k.clone())),
                                _ => None,
                            })
                            .min_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)))
                            .map(|(_, k)| (k, 0))
                    });
                    if let Some((key, attempts)) = next_pick {
                        let epoch = self.next_epoch();
                        let (session, directory) = key.clone();
                        self.sessions.insert(key.clone(), SessionRead::InFlight { epoch, attempts });
                        self.pacer = BgPacer::InFlight(key);
                        effects.push(ReadEffect::Fetch { session, directory, epoch });
                    } else {
                        self.pacer = BgPacer::Idle;
                    }
                }
                let mut next: Option<f64> = None;
                let mut has_queued = false;
                for state in self.sessions.values() {
                    match *state {
                        SessionRead::Queued { .. } => has_queued = true,
                        SessionRead::Retry { at, .. } if at <= now + 1e-9 => has_queued = true,
                        SessionRead::Retry { at, .. } => next = Some(next.map_or(at, |m| m.min(at))),
                        SessionRead::InFlight { .. } | SessionRead::Read => {}
                    }
                }
                if has_queued && let BgPacer::Pause { until } = self.pacer {
                    next = Some(next.map_or(until, |m| m.min(until)));
                }
                if let Some(at) = next {
                    effects.push(ReadEffect::WakeAfter(Duration::from_secs_f64((at - now).max(0.01))));
                }
                effects
            }
            ReadEvent::Settled { session, directory, epoch, failed, now } => {
                if self.is_stale(&session, directory.as_deref(), epoch) {
                    return Vec::new();
                }
                let key = read_key(&session, directory.as_deref());
                let entry = self.sessions.entry(key);
                let attempts = match &entry {
                    Entry::Occupied(e) => match *e.get() {
                        SessionRead::InFlight { epoch: cur, attempts } if cur == epoch => attempts,
                        SessionRead::InFlight { .. } => return Vec::new(),
                        _ => 0,
                    },
                    Entry::Vacant(_) => 0,
                };
                let mut effects = Vec::new();
                let next = if !failed {
                    SessionRead::Read
                } else {
                    let next_attempts = attempts.saturating_add(1);
                    let delay = (RETRY_BASE * f64::from(1u32 << next_attempts.saturating_sub(1).min(5))).min(RETRY_MAX);
                    effects.push(ReadEffect::WakeAfter(Duration::from_secs_f64(delay)));
                    SessionRead::Retry { at: now + delay, attempts: next_attempts }
                };
                let pacer_matches = matches!(&self.pacer, BgPacer::InFlight(k) if k == entry.key());
                match entry {
                    Entry::Occupied(mut e) => {
                        e.insert(next);
                    }
                    Entry::Vacant(v) => {
                        v.insert(next);
                    }
                }
                if pacer_matches {
                    let step_delay = if failed { BG_DRAIN_BACKOFF } else { BG_STEP };
                    self.pacer = BgPacer::Pause { until: now + step_delay };
                    if self.sessions.values().any(|s| matches!(s, SessionRead::Queued { .. } | SessionRead::Retry { .. })) {
                        effects.push(ReadEffect::WakeAfter(Duration::from_secs_f64(step_delay)));
                    }
                }
                effects
            }
            ReadEvent::Reset => {
                self.sessions.clear();
                self.pacer = BgPacer::Idle;
                self.poll_stamp.set(None);
                self.reset_epoch = self.next_epoch();
                Vec::new()
            }
        }
    }
}

fn apply_effects(s: &mut App, effects: Vec<ReadEffect>, mut tx: Option<&mut Tx>) {
    for effect in effects {
        match effect {
            ReadEffect::Fetch { session, directory, epoch } => {
                if let Source::Live { requests: Some(r), .. } = &*s.source {
                    r.send(Request::Pending { session, directory, epoch }).ok();
                }
            }
            ReadEffect::WakeAfter(delay) => {
                if let Some(tx) = tx.as_deref_mut() {
                    tx.wake_after(delay);
                }
            }
        }
    }
}

impl App {
    /// `id`'s marks, across its family.
    pub fn marks(&self, id: &str) -> Marks {
        let (permission, form) = self.family_requests(id);
        let attention = permission.is_some() || form.is_some();
        Marks {
            attention,
            busy: !attention && self.family_busy(id),
            unread: attention || self.session_untracked(id).is_some_and(SessionInfo::unread) || crate::session_menu::unread::manual(self, crate::servers::runtime::active(self), id),
        }
    }

    /// Whether anything in `root`'s family runs, has a prompt or compaction waiting in its inbox,
    /// or holds a live permission request waiting on approval (`sessionBusy`).
    pub fn family_busy(&self, root: &str) -> bool {
        self.has_live_family(root)
            || self.inboxes.iter().any(|(id, inbox)| (!inbox.items.is_empty() || inbox.compaction.is_some()) && self.root_of(id) == root)
            || self.pending.iter().any(|p| matches!(p, Pending::Permission { .. }) && self.root_of(p.session()) == root)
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
        let mut found: (Option<&str>, Option<&str>) = (None, None);
        let asked = |id: &str| self.sidebar_inbox.asked.get(id).copied().unwrap_or(i64::MAX);
        for (session, id) in &self.requests {
            if self.root_of(session) != root {
                continue;
            }
            let (form, required) = match self.pending.iter().find(|p| p.id() == id) {
                Some(Pending::Form { .. }) => (true, false),
                Some(Pending::Permission { required, .. }) => (false, *required),
                None => (!id.starts_with("per"), false),
            };
            // `project-avatar-state.ts:66` (`opencode#67687`): `metadata.required === true` still needs the user.
            if !form && (self.kernel.slots.get(&crate::permission::PERMISSION_SENT).busy(id) || (self.auto_accepts(session) && !required)) {
                continue;
            }
            let slot = if form { &mut found.1 } else { &mut found.0 };
            // The oldest, so a row's age doesn't depend on the set's order.
            if slot.is_none_or(|have| (asked(id), id.as_str()) < (asked(have), have)) {
                *slot = Some(id.as_str());
            }
        }
        found
    }

    /// Every session id that may currently hold a pending permission or form: running sessions
    /// plus sessions with cached permissions/forms (so reconnect clears requests answered while
    /// offline without booting cold idle subagent locations; `UP-115` `#65120`).
    fn request_candidates(&self) -> impl Iterator<Item = &str> {
        self.running
            .iter()
            .map(String::as_str)
            .chain(self.requests.iter().map(|(s, _)| s.as_str()))
            .chain(self.pending.iter().map(Pending::session))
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

    /// Session ids whose pending requests the Inbox reads and waits on before settling: each
    /// working or request-holding root plus every running or request-holding descendant
    /// (`inbox-model.ts:278-287`, `UP-115`).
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

fn active_tab_settled(s: &App, open_id: Option<&str>) -> bool {
    if crate::reconnect::down(s) || !rune::Tracked::untracked(&s.stops).active_sync.synced() {
        return false;
    }
    open_id.is_none_or(|id| {
        !rune::Tracked::untracked(&s.pages).is_fetching_newest(id)
            && rune::Tracked::untracked(&s.request_reads).is_settled(id)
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
    let layout = s.tab_layout();
    let (sessions_id, sessions_ver) =
        crate::session_cost::sessions_lineage_version_for(s, cells.sessions.0, cells.sessions.1);
    let flags = u8::from(layout == TabLayout::Inbox) | (u8::from(settled) << 1);
    let stamp: StatusPollStamp = (
        [
            sessions_ver, cells.running.1, cells.requests.1, cells.pending.1,
            rune::Tracked::version(&s.tabs), rune::Tracked::version(&s.route),
            source_cell.1, rr_cell.1, rune::Tracked::version(&s.queue.starts), cells.stops.1,
        ],
        [
            sessions_id, cells.running.0, cells.requests.0, cells.pending.0,
            rune::Tracked::id(&s.tabs), rune::Tracked::id(&s.route),
            source_cell.0, rr_cell.0, rune::Tracked::id(&s.queue.starts),
        ],
        flags,
        s.settings_open(),
    );
    if rr.poll_stamp.get() != Some(stamp) {
        return ParkedReadiness::ReadyNow;
    }
    if settled && let Some(due) = rr.next_timer_due() {
        return ParkedReadiness::from_clock_due(due, now, now_inst);
    }
    ParkedReadiness::Idle
}

/// Starts the reads the shown tabs and the Inbox's working roots are due. True on a change.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    if !matches!(*s.source, Source::Live { requests: Some(_), .. }) {
        return false;
    }
    let layout = s.tab_layout();
    let (deferring, settled) = {
        let active_srv = crate::servers::runtime::active(s);
        let active_open = match &*s.route {
            Route::Session { id, server } if server == active_srv && !s.queue.starts.has(id) => Some(id.as_str()),
            _ => None,
        };
        let deferring = active_open.is_some_and(|id| {
            crate::session::meta::open::is_side_effects_armed(s, active_srv, id)
        });
        let settled = !deferring && active_tab_settled(s, active_open);
        (deferring, settled)
    };
    let stamp_of = |s: &App, settled: bool| -> StatusPollStamp {
        let (sessions_id, sessions_ver) = crate::session_cost::sessions_lineage_version(s);
        let flags = u8::from(layout == TabLayout::Inbox)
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
    let rr = rune::Tracked::untracked(&s.request_reads);
    if !(settled && rr.has_timers()) && rr.poll_stamp.get() == Some(stamp_of(s, settled)) {
        return false;
    }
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
        let shown = active_open.as_deref().map(|id| s.root_of(id).to_owned());
        let ordered = crate::shell::tab_hibernate::ordered_tabs(s, &active_srv);
        let mut keys: Vec<ReadKey> = Vec::new();
        let mut push = |key: ReadKey| {
            if !keys.contains(&key) {
                keys.push(key);
            }
        };
        if layout != TabLayout::Inbox {
            for tab_id in ordered.iter().filter(|id| shown.as_deref() != Some(id.as_str())) {
                for sid in s.family_request_ids(tab_id, false) {
                    if !s.request_reads.is_read_or_active(&sid) {
                        push((sid, None));
                    }
                }
            }
        }
        if layout == TabLayout::Inbox || s.settings_open() {
            for sid in s.inbox_request_ids() {
                if !s.request_reads.is_read_or_active(&sid) {
                    push((sid, None));
                }
            }
        }
        for key in s
            .pending
            .iter()
            .map(|p| read_key(p.session(), p.directory()))
            .chain(s.requests.iter().filter(|(sid, _)| sid != "global").map(|(sid, _)| (sid.clone(), None)))
        {
            if !s.request_reads.is_key_read_or_active(&key) {
                push(key);
            }
        }
        if !keys.is_empty() || s.request_reads.has_timers() {
            let effects = s.request_reads.step(ReadEvent::SyncTabs { keys, now });
            apply_effects(s, effects, Some(tx));
        }
    }
    let rr = rune::Tracked::untracked(&s.request_reads);
    let final_settled = active_tab_settled(s, active_open.as_deref());
    rr.poll_stamp.set((!(final_settled && rr.has_timers())).then(|| stamp_of(s, final_settled)));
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
