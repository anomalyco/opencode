//! Pure restoration state, route/tab/notice DTOs, inbox disclosures, and organized-sidebar
//! serialization for `opencode-feature-restore`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use opencode_kit::servers::{ServerKey, TabKey};
use serde_json::{Value, json};

use crate::{Parked, copies, draft_doc, preview, undo};

/// The page a window shows (`Home`, a draft tab's new-session page, or a session on a server).
#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
pub enum RestoreRoute {
    #[default]
    Home,
    /// Session `id` on `server`.
    Session { server: ServerKey, id: String },
    /// "New session": an empty page with the composer, shown by the draft tab with this id.
    Draft(String),
}

impl RestoreRoute {
    pub fn session(server: ServerKey, id: impl Into<String>) -> RestoreRoute {
        RestoreRoute::Session { server, id: id.into() }
    }

    /// The draft key for this route: a session's id, or a draft tab's.
    pub fn draft_key(&self) -> Option<String> {
        match self {
            RestoreRoute::Session { id, .. } | RestoreRoute::Draft(id) => Some(id.clone()),
            RestoreRoute::Home => None,
        }
    }

    /// Session id when on a session route.
    pub fn session_id(&self) -> Option<&str> {
        match self {
            RestoreRoute::Session { id, .. } => Some(id.as_str()),
            RestoreRoute::Home | RestoreRoute::Draft(_) => None,
        }
    }

    /// Server key when on a session route.
    pub fn server(&self) -> Option<&ServerKey> {
        match self {
            RestoreRoute::Session { server, .. } => Some(server),
            RestoreRoute::Home | RestoreRoute::Draft(_) => None,
        }
    }
}

/// The draft key for a route: a session's id, or a draft tab's.
pub fn draft_key(route: &RestoreRoute) -> Option<String> {
    route.draft_key()
}

/// Pure-data descriptor of one open window tab relevant to restoration and persistence.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct RestoreTab {
    /// Unique tab identifier in the window (`Tab::uid`).
    pub uid: String,
    /// Session ID or draft ID (`draft_...`).
    pub id: String,
    /// Server the session lives on, or where a draft's session will start.
    pub server: ServerKey,
    /// Saved tab title (empty for drafts or untitled sessions).
    pub title: String,
    /// `true` for a "New session" draft tab.
    pub is_draft: bool,
}

impl RestoreTab {
    /// Its identity in the window's stored rows (`TabKey`).
    pub fn key(&self) -> TabKey {
        if self.is_draft {
            TabKey::draft(self.id.clone())
        } else {
            TabKey::session(self.server.clone(), self.id.clone())
        }
    }

    /// Whether this tab is session `id` on `server`, or draft `id`.
    pub fn matches(&self, server: &ServerKey, id: &str) -> bool {
        self.id == id && (self.is_draft || self.server == *server)
    }
}

/// Persisted organized-sidebar fields (`sidebar.organize`): Projects collapsed state,
/// expanded `<server>:<project>` keys, and per-server project order.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct OrganizeState {
    pub collapsed: bool,
    pub expanded: HashSet<String>,
    pub order: BTreeMap<String, Vec<String>>,
}

/// What the windows are told about where their persisted state lives (`storage::Notice`), once,
/// by the first window to take it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StorageNotice {
    /// The database couldn't open (why): this run keeps its changes in memory.
    Memory(String),
    /// Another copy of OpenCode has this profile open: this run keeps its changes in memory.
    InUse,
    /// Another copy of OpenCode is finishing a save: windows show the last save until it has.
    Waiting,
    /// The saved state was damaged: kept at this path, and the app started a new one.
    Damaged(String),
    /// Another process holds the file: windows show its last checkpoint, and nothing is saved.
    Checkpoint,
    /// Another process holds the file and won't let it be read: first-run screen, nothing saved.
    FirstRun,
    /// The file came free and still holds what windows show, or writes succeed again.
    Saving,
    /// Writes to the database fail: changes stay in memory until a write succeeds.
    NotSaving { full: bool, why: String },
    /// Some Official Desktop drafts could not be migrated (missing chunk/attachment blob); Official's
    /// folder was not modified and still holds them at `official_dir`.
    SeedDroppedDrafts { count: usize, official_dir: String },
}

/// Where the inbox lists its working sessions (`sidebar.inbox`'s `workingPlacement`).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum WorkingPlacement {
    /// A shelf pinned below the scrolling list.
    #[default]
    Shelf,
    /// A group in the list, between the active and the archived sessions.
    Inline,
}

impl WorkingPlacement {
    pub fn name(self) -> &'static str {
        match self {
            WorkingPlacement::Shelf => "shelf",
            WorkingPlacement::Inline => "inline",
        }
    }
}

/// The inbox's disclosures, as Desktop's `sidebar.inbox` (`inbox.tsx`): Working open, Recent
/// showing its first ten, Archived shut, Working on its shelf; and Home's automation folds, shut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InboxUi {
    pub working_expanded: bool,
    pub recent_expanded: bool,
    pub archived_expanded: bool,
    pub working_placement: WorkingPlacement,
    pub home_automations: bool,
}

impl Default for InboxUi {
    fn default() -> Self {
        InboxUi { working_expanded: true, recent_expanded: false, archived_expanded: false, working_placement: WorkingPlacement::Shelf, home_automations: false }
    }
}

impl InboxUi {
    pub fn to_json(self) -> Value {
        self.to_json_with_cutoffs(None)
    }

    pub fn to_json_with_cutoffs(self, cutoffs: Option<&BTreeMap<String, i64>>) -> Value {
        let mut out = json!({
            "workingExpanded": self.working_expanded,
            "recentExpanded": self.recent_expanded,
            "archivedExpanded": self.archived_expanded,
            "workingPlacement": self.working_placement.name(),
            "homeAutomationsExpanded": self.home_automations,
        });
        if let (Some(map), Some(obj)) = (cutoffs, out.as_object_mut()) {
            let entries: serde_json::Map<String, Value> = map.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            obj.insert("serverCutoffs".into(), Value::Object(entries));
        }
        out
    }

    pub fn from_json(v: &Value) -> InboxUi {
        let d = InboxUi::default();
        InboxUi {
            working_expanded: v["workingExpanded"].as_bool().unwrap_or(d.working_expanded),
            recent_expanded: v["recentExpanded"].as_bool().unwrap_or(d.recent_expanded),
            archived_expanded: v["archivedExpanded"].as_bool().unwrap_or(d.archived_expanded),
            working_placement: if v["workingPlacement"].as_str() == Some("inline") { WorkingPlacement::Inline } else { WorkingPlacement::Shelf },
            home_automations: v["homeAutomationsExpanded"].as_bool().unwrap_or(d.home_automations),
        }
    }
}

/// Parses `sidebar.inbox`'s persisted `serverCutoffs` map (`opencode#67442`), dropping non-finite
/// or non-numeric entries while preserving the rest. Returns `None` when the key is absent.
pub fn parse_inbox_server_cutoffs(v: &Value) -> Option<BTreeMap<String, i64>> {
    let obj = v.get("serverCutoffs")?.as_object()?;
    let mut map = BTreeMap::new();
    for (k, val) in obj {
        if let Some(ms) = val.as_i64().or_else(|| val.as_f64().filter(|n| n.is_finite()).map(|n| n as i64)) {
            map.insert(k.clone(), ms);
        }
    }
    Some(map)
}

/// Trailing quiet delay before route-switch-driven draft reconciliation runs `drafts_stamp`
/// and `sync_all_drafts` during rapid tab switching (`Alt+Down`).
pub(crate) const ROUTE_DRAFT_SETTLE_SECS: f64 = 0.25;
/// Maximum delay from the first route switch before reconciling drafts under continuous repeats.
pub(crate) const ROUTE_DRAFT_MAX_WAIT_SECS: f64 = 0.50;
/// Trailing quiet delay before `poll_preview(false)` encodes a newly-routed tab's boot preview
/// and queues background offline-copy encoding during rapid tab switching.
pub(crate) const PREVIEW_ROUTE_SETTLE_SECS: f64 = 0.25;

/// Explicit trailing debounce state machine coalescing route-switch-driven draft reconciliation
/// while keeping same-route typing, attachment, and quote edits immediate (`0 ms`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum RouteDraftDebounce {
    #[default]
    Clean,
    Pending {
        seen_route: u64,
        seen_composer: (u64, u64, u64, u64),
        first_dirty: f64,
        due: f64,
        wake_armed: f64,
    },
}

pub(crate) enum RouteDraftDebounceEvent {
    RouteDirty { route: u64, composer: (u64, u64, u64, u64), now: f64 },
    Flushed,
}

pub(crate) enum RouteDraftDebounceEffect {
    Skip,
    WakeAt(f64),
    FlushNow,
}

impl RouteDraftDebounce {
    pub(crate) fn is_pending(self) -> bool {
        matches!(self, Self::Pending { .. })
    }

    pub(crate) fn reset(cell: &Cell<Self>) {
        let mut d = cell.get();
        let _ = d.step(RouteDraftDebounceEvent::Flushed);
        cell.set(d);
    }

    pub(crate) fn step(&mut self, event: RouteDraftDebounceEvent) -> RouteDraftDebounceEffect {
        match (*self, event) {
            (_, RouteDraftDebounceEvent::Flushed) => {
                *self = Self::Clean;
                RouteDraftDebounceEffect::Skip
            }
            (_, RouteDraftDebounceEvent::RouteDirty { now, .. }) if !now.is_finite() => {
                *self = Self::Clean;
                RouteDraftDebounceEffect::FlushNow
            }
            (Self::Clean, RouteDraftDebounceEvent::RouteDirty { route, composer, now }) => {
                let due = now + ROUTE_DRAFT_SETTLE_SECS;
                *self = Self::Pending {
                    seen_route: route,
                    seen_composer: composer,
                    first_dirty: now,
                    due,
                    wake_armed: due,
                };
                RouteDraftDebounceEffect::WakeAt(due)
            }
            (
                Self::Pending { seen_route, seen_composer, first_dirty, due, wake_armed },
                RouteDraftDebounceEvent::RouteDirty { route, composer, now },
            ) => {
                if route == seen_route && composer != seen_composer {
                    *self = Self::Clean;
                    return RouteDraftDebounceEffect::FlushNow;
                }
                let origin = first_dirty.min(now);
                let next_due = if route == seen_route && now >= first_dirty {
                    due
                } else {
                    (now + ROUTE_DRAFT_SETTLE_SECS).min(origin + ROUTE_DRAFT_MAX_WAIT_SECS)
                };
                if now + 1e-6 >= next_due {
                    *self = Self::Clean;
                    RouteDraftDebounceEffect::FlushNow
                } else if wake_armed > now + 1e-6 && wake_armed <= next_due + 1e-6 {
                    *self = Self::Pending {
                        seen_route: route,
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed,
                    };
                    RouteDraftDebounceEffect::Skip
                } else {
                    *self = Self::Pending {
                        seen_route: route,
                        seen_composer: composer,
                        first_dirty: origin,
                        due: next_due,
                        wake_armed: next_due,
                    };
                    RouteDraftDebounceEffect::WakeAt(next_due)
                }
            }
        }
    }
}

/// Explicit trailing debounce state machine for non-urgent `poll_preview(false)` route changes.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PreviewRouteDebounce {
    #[default]
    Unseen,
    Settled { route_ver: u64 },
    Waiting { route_ver: u64, due: f64 },
}

pub(crate) enum PreviewDebounceEvent {
    Poll { route_ver: Option<u64>, now: f64, force: bool },
}

pub(crate) enum PreviewDebounceEffect {
    Run { flush_departed_live: bool },
    DeferIncoming { flush_departed_live: bool },
}

impl PreviewRouteDebounce {
    pub(crate) fn due(self) -> Option<f64> {
        match self {
            Self::Waiting { due, .. } => Some(due),
            Self::Unseen | Self::Settled { .. } => None,
        }
    }

    pub(crate) fn step(&mut self, event: PreviewDebounceEvent) -> PreviewDebounceEffect {
        let PreviewDebounceEvent::Poll { route_ver, now, force } = event;
        let Some(cur) = route_ver else {
            *self = Self::Unseen;
            return PreviewDebounceEffect::Run { flush_departed_live: true };
        };
        if force || !now.is_finite() {
            *self = Self::Settled { route_ver: cur };
            return PreviewDebounceEffect::Run { flush_departed_live: true };
        }
        match *self {
            Self::Unseen => {
                *self = Self::Settled { route_ver: cur };
                PreviewDebounceEffect::Run { flush_departed_live: true }
            }
            Self::Settled { route_ver: prev } if prev == cur => {
                PreviewDebounceEffect::Run { flush_departed_live: false }
            }
            Self::Settled { .. } => {
                *self = Self::Waiting { route_ver: cur, due: now + PREVIEW_ROUTE_SETTLE_SECS };
                PreviewDebounceEffect::DeferIncoming { flush_departed_live: true }
            }
            Self::Waiting { route_ver: prev, .. } if prev != cur => {
                *self = Self::Waiting { route_ver: cur, due: now + PREVIEW_ROUTE_SETTLE_SECS };
                PreviewDebounceEffect::DeferIncoming { flush_departed_live: false }
            }
            Self::Waiting { due, .. } if now + 1e-4 >= due => {
                *self = Self::Settled { route_ver: cur };
                PreviewDebounceEffect::Run { flush_departed_live: false }
            }
            Self::Waiting { .. } => PreviewDebounceEffect::DeferIncoming { flush_departed_live: false },
        }
    }
}

/// Trailing quiet delay before live `restore.persist` serializes and diffs dirty state.
pub(crate) const PERSIST_SETTLE_SECS: f64 = 1.0;
/// Maximum delay from the first unpersisted change during continuous drag, typing, or streaming.
pub(crate) const PERSIST_MAX_WAIT_SECS: f64 = 2.0;

/// Explicit debounce state machine for scheduled `restore.persist` version changes.
/// Stored in a `Cell` on [`Restore`] so tracking dirty windows never bumps the tracked slot.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum PersistDebounce {
    #[default]
    Clean,
    Pending { seen: RestoreVersions, first_dirty: f64, due: f64, wake_armed: f64 },
}

pub(crate) enum PersistDebounceEvent {
    Poll { current: RestoreVersions, persisted: Option<RestoreVersions>, deferred_ready: bool, now: f64 },
    Flushed,
}

pub(crate) enum PersistDebounceEffect {
    Skip,
    WakeAt(f64),
    FlushNow,
}

impl PersistDebounce {
    pub(crate) fn step(&mut self, event: PersistDebounceEvent) -> PersistDebounceEffect {
        match (*self, event) {
            (_, PersistDebounceEvent::Flushed) => {
                *self = Self::Clean;
                PersistDebounceEffect::Skip
            }
            (_, PersistDebounceEvent::Poll { current, persisted: Some(prev), deferred_ready: false, .. })
                if current == prev =>
            {
                *self = Self::Clean;
                PersistDebounceEffect::Skip
            }
            // Initial poll, hydration transitions, and post-drag deferred side flush run immediately.
            (_, PersistDebounceEvent::Poll { current, persisted, deferred_ready, .. })
                if deferred_ready || persisted.is_none_or(|p| p.hydrated != current.hydrated) =>
            {
                *self = Self::Clean;
                PersistDebounceEffect::FlushNow
            }
            (Self::Clean, PersistDebounceEvent::Poll { current, now, .. }) => {
                let due = now + PERSIST_SETTLE_SECS;
                *self = Self::Pending { seen: current, first_dirty: now, due, wake_armed: due };
                PersistDebounceEffect::WakeAt(due)
            }
            (Self::Pending { seen, first_dirty, due, wake_armed }, PersistDebounceEvent::Poll { current, now, .. }) => {
                let origin = first_dirty.min(now);
                let next_due = if current == seen && now >= first_dirty {
                    due
                } else {
                    (now + PERSIST_SETTLE_SECS).min(origin + PERSIST_MAX_WAIT_SECS)
                };
                if now + 1e-6 >= next_due {
                    *self = Self::Clean;
                    PersistDebounceEffect::FlushNow
                } else if wake_armed > now + 1e-6 && wake_armed <= next_due + 1e-6 {
                    *self = Self::Pending { seen: current, first_dirty: origin, due: next_due, wake_armed };
                    PersistDebounceEffect::Skip
                } else {
                    *self = Self::Pending { seen: current, first_dirty: origin, due: next_due, wake_armed: next_due };
                    PersistDebounceEffect::WakeAt(next_due)
                }
            }
        }
    }
}

/// Cheap monotonic version tuple read per poll so [`crate::poll_restore`] skips hashing and
/// sorting on idle frames and rebuilds only the dirty persistence groups when something changes.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct RestoreVersions {
    pub route: u64,
    pub tabs: u64,
    pub home_return: u64,
    pub composer: u64,
    pub attach: u64,
    pub sidebar_open: u64,
    pub sidebar_w: u64,
    pub closed: u64,
    pub project_state: u64,
    pub side: u64,
    pub restore: u64,
    pub add_menu: u64,
    pub quote: u64,
    pub home_state: u64,
    pub settings_screen: u64,
    pub settings_pages: u64,
    pub sessions: u64,
    pub checkout: u64,
    pub launch: u64,
    pub hydrated: bool,
}

/// Content digest `(byte_len, hash_lo, hash_hi)` of serialized JSON text, replacing full
/// `serde_json::Value` DOM trees and draft `String`s in [`Written`].
pub(crate) type Digest = (usize, u64, u64);

struct DigestWriter {
    len: usize,
    h1: DefaultHasher,
    h2: DefaultHasher,
}

impl DigestWriter {
    fn new() -> Self {
        let mut h2 = DefaultHasher::new();
        h2.write(&[0x5a, 0xa5, 0x3c, 0xc3, 0x96, 0x69, 0xf0, 0x0f]);
        Self { len: 0, h1: DefaultHasher::new(), h2 }
    }

    fn feed(&mut self, buf: &[u8]) {
        self.len = self.len.saturating_add(buf.len());
        self.h1.write(buf);
        self.h2.write(buf);
    }

    fn finish(self) -> Digest {
        (self.len, self.h1.finish(), self.h2.finish())
    }
}

impl std::io::Write for DigestWriter {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.feed(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
}

pub(crate) fn digest_str(s: &str) -> Digest {
    let mut w = DigestWriter::new();
    w.feed(s.as_bytes());
    w.finish()
}

pub(crate) fn digest_value(v: &Value) -> Digest {
    let mut w = DigestWriter::new();
    serde_json::to_writer(&mut w, v).ok();
    w.finish()
}

/// Content digests of the rows this window last wrote (or read): its keys and each draft document.
#[derive(Default)]
pub(crate) struct Written {
    pub(crate) keys: HashMap<&'static str, Digest>,
    pub(crate) drafts: HashMap<String, Digest>,
}

impl Written {
    pub(crate) fn estimated_bytes(&self) -> usize {
        let mut total = self
            .keys
            .capacity()
            .saturating_mul(size_of::<&'static str>() + size_of::<Digest>() + 1)
            .saturating_add(self.drafts.capacity().saturating_mul(size_of::<String>() + size_of::<Digest>() + 1));
        for k in self.drafts.keys() {
            total = total.saturating_add(k.capacity());
        }
        total
    }
}

/// The window's state beyond what the first frame needed. The boot packet holds the shown draft
/// and no closed tabs; once the storage is ready the rest comes in, and only then may the
/// window write its closed tabs or remove a draft it never saw.
#[derive(Debug, Default)]
pub enum Hydration {
    /// Built from the boot packet.
    #[default]
    Boot,
    /// Some drafts are being read from disk; `read` turns true once they're in memory.
    Loading { read: Arc<AtomicBool> },
    /// Everything is in.
    Done,
}

#[derive(Default)]
pub struct Restore {
    /// Unsent composer text per draft key; the open one lives in the host's composer.
    pub drafts: HashMap<String, String>,
    /// The rest of each draft that isn't shown: attachments, quotes, pills (`parked`).
    pub parked: HashMap<String, Parked>,
    /// Which draft the host's composer holds.
    pub shown: Option<String>,
    pub inbox: InboxUi,
    /// Per-server inbox cutoff timestamps in epoch ms (`sidebar.inbox.serverCutoffs`, `opencode#67442`).
    /// `None` until first initialized; `0` means no cutoff (already-connected server).
    pub inbox_server_cutoffs: Option<BTreeMap<String, i64>>,
    /// The saved tabs and closed tabs this build can't read, written back after its own
    /// (`WindowDoc::unread_tabs`), so a launch never loses a tab it doesn't show.
    pub unread_tabs: Vec<Value>,
    pub(crate) unread_closed: Vec<Value>,
    /// Content digests of each row as last written (`RefCell` so write-behind bookkeeping never
    /// bumps the `RESTORE` tracked slot).
    pub(crate) written: RefCell<Written>,
    pub(crate) stamp: Cell<Option<u64>>,
    /// Last seen monotonic version tuple from `RestoreHost::restore_versions` (`Cell` so recording
    /// post-write versions never bumps the `RESTORE` tracked slot).
    pub(crate) versions: Cell<Option<RestoreVersions>>,
    /// Debounce phase for per-frame scheduled `restore.persist` ticks (`Cell`: zero slot bumps).
    pub(crate) debounce: Cell<PersistDebounce>,
    /// Debounce phase coalescing route-driven draft stamps during rapid tab switching (`Cell`).
    pub(crate) route_draft_debounce: Cell<RouteDraftDebounce>,
    /// Last observed `route` version in `flush_drafts_immediate` (`Cell`), independent of
    /// `versions` so same-route edits stay immediate even while `PersistDebounce` lags 1–2 s.
    pub(crate) last_seen_route: Cell<Option<u64>>,
    /// Debounce phase coalescing non-urgent preview/copy encoding on rapid tab switches (`Cell`).
    pub(crate) preview_debounce: Cell<PreviewRouteDebounce>,
    /// Last `route` version forwarded to `set_active_exit_session` immediately on route switch.
    pub(crate) exit_route_ver: Cell<Option<u64>>,
    /// Last `(restore, tabs, route, checkout, hydrated)` tuple checked by immediate draft journaling.
    pub(crate) full_drafts_ver: Cell<Option<(u64, u64, u64, u64, bool)>>,
    /// Order-independent hash of the last open-tab + routed-session ID set used for `side`/`side.rest`.
    pub(crate) hot_side_hash: Cell<Option<u64>>,
    /// Last verified 128-bit stamp of `side.rest`'s persisted non-hot sessions + `shared_open`
    /// while hydrated (`None` before first hydrated diff or after invalidation).
    pub(crate) side_rest_stamp: Cell<Option<(u64, u64)>>,
    /// `(side_version, resize_only_bumps)` baseline as of the last verified `side.rest` stamp.
    pub(crate) side_rest_ver: Cell<Option<(u64, u64)>>,
    /// `true` when a scheduled poll deferred `side` / `side.rest` persistence during an active
    /// resize drag, cleared on the first flush after drag end/cancel or on `poll_restore_now`.
    pub(crate) side_deferred: Cell<bool>,
    /// Last verified 128-bit canonical stamp of all non-empty drafts and their resolved tab keys
    /// (`None` before first full sync, after an active-draft write, or after invalidation).
    pub(crate) drafts_stamp: Cell<Option<(u64, u64)>>,
    /// Whether the window has what the boot didn't hold: its closed tabs and other drafts.
    pub(crate) hydration: Hydration,
    /// Raw `session_preview` bytes taken from the boot packet for inactive open tabs so switching
    /// tabs paints Frame 0 synchronously after the boot packet is dropped.
    pub(crate) boot_previews: HashMap<(ServerKey, String), Vec<u8>>,
    pub(crate) previews: preview::Previews,
    pub(crate) copies: copies::Copies,
    /// Which blob holds each draft file's bytes (`draft_doc`).
    pub(crate) blobs: draft_doc::Blobs,
    /// Each draft's own editor while another shows: its undo history comes back with it.
    pub(crate) edits: HashMap<String, rune::TextEdit>,
    /// What each draft's stored undo history was last written as (`undo`).
    pub(crate) undo: undo::Kept,
}

impl Restore {
    /// Whether the window has everything it saved (`Hydration::Done`).
    pub fn hydrated(&self) -> bool {
        matches!(self.hydration, Hydration::Done)
    }

    /// Current hydration phase.
    pub fn hydration(&self) -> &Hydration {
        &self.hydration
    }

    /// Saved closed-tab entries this build could not decode, preserved on write.
    pub fn unread_closed(&self) -> &[Value] {
        &self.unread_closed
    }

    /// Clears cached poll stamps via `Cell` so the next [`crate::poll_restore`] performs a full
    /// rebuild and digest diff (used on forced flush / shutdown without bumping `RESTORE`).
    pub fn invalidate_cached_stamps(&self) {
        self.stamp.set(None);
        self.versions.set(None);
        self.debounce.set(PersistDebounce::Clean);
        self.route_draft_debounce.set(RouteDraftDebounce::Clean);
        self.last_seen_route.set(None);
        self.preview_debounce.set(PreviewRouteDebounce::Unseen);
        self.exit_route_ver.set(None);
        self.full_drafts_ver.set(None);
        self.hot_side_hash.set(None);
        self.side_rest_stamp.set(None);
        self.side_rest_ver.set(None);
        self.side_deferred.set(false);
        self.drafts_stamp.set(None);
    }

    /// Forces the next [`crate::poll_restore`] to re-check every persistence group.
    pub(crate) fn invalidate_stamp(&self) {
        self.invalidate_cached_stamps();
    }

    /// The drafts whose blob files are still on their way from storage.
    pub(crate) fn blobs_pending(&self) -> impl Iterator<Item = &String> + '_ {
        self.blobs.pending_keys()
    }

    /// Untracked pre-check whether [`crate::trim_restore`] has stale `boot_previews` (only after
    /// initial hydration completes, [`preview::BOOT_PREVIEW_TTL_SECS`] elapses, and
    /// `can_drop_boot_preview` approves the owning server) or off-route/expired `copies.deferred`
    /// buffers to flush or reclaim (so clean windows never bump `RESTORE`).
    pub fn has_trimmable(
        &self,
        current_route: Option<(&ServerKey, &str)>,
        clock: f64,
        force_deferred: bool,
        can_drop_boot_preview: Option<&dyn Fn(&ServerKey) -> bool>,
    ) -> bool {
        let stale_boot = can_drop_boot_preview.is_some_and(|can_drop| {
            self.hydrated()
                && clock.is_finite()
                && clock >= preview::BOOT_PREVIEW_TTL_SECS
                && (self.boot_previews.keys().any(|(srv, _)| can_drop(srv))
                    || (self.boot_previews.is_empty() && self.boot_previews.capacity() > 0))
        });
        stale_boot || self.copies.has_trimmable_deferred(current_route, clock, force_deferred)
    }

    /// Approximate heap bytes retained across `copies` (including `copies.deferred`),
    /// `boot_previews`, `written`, `previews`, `drafts`, `parked`, `edits`, and `undo`.
    ///
    /// Intentionally excludes small tracking metadata (`blobs`, `unread_tabs`, `unread_closed`,
    /// `inbox_server_cutoffs`, `shown`, shared `ServerKey` `Arc<str>` payloads, and
    /// `Quote::source` JSON values) and approximates private `rune::TextEdit` undo/redo step
    /// payloads at 64 B per step.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes_with(Parked::estimated_bytes)
    }

    /// Like [`Self::estimated_bytes`], deduplicating shared `Attachment::bytes` (`Arc<[u8]>`)
    /// payloads inside `parked` drafts against `seen_bytes`.
    pub fn estimated_bytes_dedup(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        self.estimated_bytes_with(|p| p.estimated_bytes_dedup(seen_bytes))
    }

    fn estimated_bytes_with(&self, mut parked_bytes: impl FnMut(&Parked) -> usize) -> usize {
        let written_bytes = self.written.try_borrow().map_or(0, |w| w.estimated_bytes());
        let mut total = self
            .copies
            .estimated_bytes()
            .saturating_add(self.undo.estimated_bytes())
            .saturating_add(written_bytes)
            .saturating_add(self.previews.estimated_bytes())
            .saturating_add(
                self.boot_previews
                    .capacity()
                    .saturating_mul(size_of::<(ServerKey, String)>() + size_of::<Vec<u8>>() + 1),
            )
            .saturating_add(
                self.drafts
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<String>() + 1),
            )
            .saturating_add(
                self.parked
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<Parked>() + 1),
            )
            .saturating_add(
                self.edits
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<rune::TextEdit>() + 1),
            );
        for ((_, id), bytes) in &self.boot_previews {
            total = total.saturating_add(id.capacity()).saturating_add(bytes.capacity());
        }
        for (k, v) in &self.drafts {
            total = total.saturating_add(k.capacity()).saturating_add(v.capacity());
        }
        for (k, p) in &self.parked {
            total = total.saturating_add(k.capacity()).saturating_add(parked_bytes(p));
        }
        for (k, e) in &self.edits {
            let (undo, redo) = e.history_len();
            total = total
                .saturating_add(k.capacity())
                .saturating_add(e.text.capacity())
                .saturating_add(undo.saturating_add(redo).saturating_mul(64));
        }
        total
    }
}

/// The organized sidebar's open projects, sorted, so the file and its stamp don't depend on
/// the set's order.
pub(crate) fn organize_expanded_sorted(expanded: &HashSet<String>) -> Vec<&String> {
    let mut ids: Vec<&String> = expanded.iter().collect();
    ids.sort();
    ids
}

/// The organized sidebar's state as Desktop's `sidebar.organize` keeps it: Projects shut,
/// the projects open to their sessions and the projects' order.
pub fn organize_json(collapsed: bool, expanded: &HashSet<String>, order: &BTreeMap<String, Vec<String>>) -> Value {
    // `expanded`: `Record<"<server>:<project>", boolean>`; `order`: `Record<server, id[]>`.
    let expanded_map: serde_json::Map<String, Value> = organize_expanded_sorted(expanded)
        .into_iter()
        .map(|k| (k.clone(), Value::Bool(true)))
        .collect();
    json!({ "projectsCollapsed": collapsed, "expanded": expanded_map, "order": order })
}

/// Decodes Desktop's `sidebar.organize` JSON (including legacy pre-mixed-server plain lists).
pub fn parse_organize(v: &Value) -> OrganizeState {
    let strings = |v: &Value| v.as_array().into_iter().flatten().filter_map(|s| Some(s.as_str()?.to_owned())).collect::<Vec<_>>();
    // Saved before servers mixed: plain lists, of the app's own server's projects.
    let own = ServerKey::SIDECAR;
    let collapsed = v["projectsCollapsed"].as_bool().unwrap_or(false);
    let expanded = match &v["expanded"] {
        Value::Object(m) => m.iter().filter(|(_, on)| on.as_bool() == Some(true)).map(|(k, _)| k.clone()).collect(),
        list => strings(list).into_iter().map(|id| format!("{own}:{id}")).collect(),
    };
    let order = match &v["order"] {
        Value::Object(m) => m.iter().map(|(k, ids)| (k.clone(), strings(ids))).collect(),
        Value::Array(_) => std::iter::once((own.to_owned(), strings(&v["order"]))).collect(),
        _ => BTreeMap::new(),
    };
    OrganizeState { collapsed, expanded, order }
}
