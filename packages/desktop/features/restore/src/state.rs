//! Pure restoration state, route/tab/notice DTOs, inbox disclosures, and organized-sidebar
//! serialization for `opencode-feature-restore`.

use std::cell::{Cell, RefCell};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

use opencode_kit::servers::{ServerKey, TabKey};
use serde_json::{Value, json};

use crate::{Parked, copies, draft_doc, preview, undo};

mod debounce;
mod digest;
pub(crate) use digest::{Digest, Written, digest_str, digest_value};
mod draft_text;

pub(crate) use debounce::{
    DRAFT_PERSIST_WAKE_KEY, DraftPersistDebounce, DraftPersistDebounceEffect,
    DraftPersistDebounceEvent, PersistDebounce, PersistDebounceEffect, PersistDebounceEvent,
    PreviewDebounceEffect, PreviewDebounceEvent, PreviewRouteDebounce, RouteDraftDebounce,
    RouteDraftDebounceEffect, RouteDraftDebounceEvent,
};
pub use draft_text::DraftText;
pub(crate) use draft_text::{
    fnv1a64, map_has_slack, set_has_slack, shrink_map_2x, shrink_set_2x, shrink_vec_2x,
    vec_has_slack,
};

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
        RestoreRoute::Session {
            server,
            id: id.into(),
        }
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
    /// Official Desktop migration failed (either deferred to retry next launch, or settled after
    /// exhausting retries). Official Desktop's data was not modified.
    SeedFailed { why: String, settled: bool },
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
/// showing its first ten, Snoozed and Archived shut, Working on its shelf; and Home's automation folds, shut.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct InboxUi {
    pub working_expanded: bool,
    pub recent_expanded: bool,
    pub snoozed_expanded: bool,
    pub archived_expanded: bool,
    pub working_placement: WorkingPlacement,
    pub home_automations: bool,
}

impl Default for InboxUi {
    fn default() -> Self {
        InboxUi {
            working_expanded: true,
            recent_expanded: false,
            snoozed_expanded: false,
            archived_expanded: false,
            working_placement: WorkingPlacement::Shelf,
            home_automations: false,
        }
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
            "snoozedExpanded": self.snoozed_expanded,
            "archivedExpanded": self.archived_expanded,
            "workingPlacement": self.working_placement.name(),
            "homeAutomationsExpanded": self.home_automations,
        });
        if let (Some(map), Some(obj)) = (cutoffs, out.as_object_mut()) {
            let entries: serde_json::Map<String, Value> =
                map.iter().map(|(k, v)| (k.clone(), json!(v))).collect();
            obj.insert("serverCutoffs".into(), Value::Object(entries));
        }
        out
    }

    pub fn from_json(v: &Value) -> InboxUi {
        let d = InboxUi::default();
        InboxUi {
            working_expanded: v["workingExpanded"].as_bool().unwrap_or(d.working_expanded),
            recent_expanded: v["recentExpanded"].as_bool().unwrap_or(d.recent_expanded),
            snoozed_expanded: v["snoozedExpanded"].as_bool().unwrap_or(d.snoozed_expanded),
            archived_expanded: v["archivedExpanded"]
                .as_bool()
                .unwrap_or(d.archived_expanded),
            working_placement: if v["workingPlacement"].as_str() == Some("inline") {
                WorkingPlacement::Inline
            } else {
                WorkingPlacement::Shelf
            },
            home_automations: v["homeAutomationsExpanded"]
                .as_bool()
                .unwrap_or(d.home_automations),
        }
    }
}

/// Parses `sidebar.inbox`'s persisted `serverCutoffs` map (`opencode#67442`), dropping non-finite
/// or non-numeric entries while preserving the rest. Returns `None` when the key is absent.
pub fn parse_inbox_server_cutoffs(v: &Value) -> Option<BTreeMap<String, i64>> {
    let obj = v.get("serverCutoffs")?.as_object()?;
    let mut map = BTreeMap::new();
    for (k, val) in obj {
        if let Some(ms) = val
            .as_i64()
            .or_else(|| val.as_f64().filter(|n| n.is_finite()).map(|n| n as i64))
        {
            map.insert(k.clone(), ms);
        }
    }
    Some(map)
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
    pub browser: u64,
    pub restore: u64,
    pub parked_drafts: u64,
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

/// Steady-state poll stamp for [`crate::preview::poll_preview`] (`now == false`), short-circuiting
/// unchanged idle/streaming polls once route debouncing and deferred copy queues are idle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PreviewPollStamp {
    pub(crate) route_ver: u64,
    pub(crate) checkout_ver: u64,
    pub(crate) transcript_ver: u64,
    pub(crate) busy: bool,
    pub(crate) cold: bool,
    pub(crate) has_gap: bool,
}

/// Cached active draft's resolved [`TabKey`] and encoded key, valid while `(tabs, route, checkout)`
/// versions and `shown` stay unchanged.
pub(crate) struct ActiveDraftKey {
    pub(crate) ver: (u64, u64, u64),
    pub(crate) shown: String,
    pub(crate) tab: TabKey,
    pub(crate) encoded: String,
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
    /// Unsent composer text per draft key (synchronous zstd/deflate compressed when settled
    /// `>= 512 B`); the open one lives in the host's composer.
    pub drafts: HashMap<String, DraftText>,
    /// The rest of each draft that isn't shown: attachments, quotes, pills (`parked`).
    pub parked: HashMap<String, Parked>,
    /// Which draft the host's composer holds.
    pub shown: Option<String>,
    /// Display-only owning server for [`Self::shown`] when on a session route.
    pub(crate) shown_server: Option<ServerKey>,
    /// Display-only owning server captured for parked session drafts (sidebar indicator).
    pub(crate) draft_owners: HashMap<String, ServerKey>,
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
    /// Monotonic revision bumped strictly when `drafts`, `parked`, or `blobs` mutate (`Cell`),
    /// decoupling `full_drafts_changed` from unrelated `RESTORE` bumps during single-tab typing.
    pub(crate) parked_drafts_rev: Cell<u64>,
    /// Debounce phase for per-frame scheduled `restore.persist` ticks (`Cell`: zero slot bumps).
    pub(crate) debounce: Cell<PersistDebounce>,
    /// Debounce phase coalescing active-composer draft journaling (`Cell`: zero slot bumps).
    pub(crate) draft_debounce: Cell<DraftPersistDebounce>,
    /// Server owning the pending debounced active draft so cross-server flushes never miskey it.
    pub(crate) pending_draft_server: RefCell<Option<ServerKey>>,
    /// Debounce phase coalescing route-driven draft stamps during rapid tab switching (`Cell`).
    pub(crate) route_draft_debounce: Cell<RouteDraftDebounce>,
    /// Last observed `route` version in `flush_drafts_immediate` (`Cell`), independent of
    /// `versions` so same-route edits stay immediate even while `PersistDebounce` lags 1–2 s.
    pub(crate) last_seen_route: Cell<Option<u64>>,
    /// Debounce phase coalescing non-urgent preview/copy encoding on rapid tab switches (`Cell`).
    pub(crate) preview_debounce: Cell<PreviewRouteDebounce>,
    /// Last steady-state stamp seen by `preview::poll_preview(host, false)` (`Cell`: zero slot bumps).
    pub(crate) preview_poll_stamp: Cell<Option<PreviewPollStamp>>,
    /// Last `route` version forwarded to `set_active_exit_session` immediately on route switch.
    pub(crate) exit_route_ver: Cell<Option<u64>>,
    /// Last `(restore, tabs, route, checkout, hydrated)` tuple checked by immediate draft journaling.
    pub(crate) full_drafts_ver: Cell<Option<(u64, u64, u64, u64, bool)>>,
    /// Cached active draft's resolved `(TabKey, encoded_key)` (`RefCell`: zero slot bumps).
    pub(crate) active_draft_key: RefCell<Option<ActiveDraftKey>>,
    /// Order-independent hash of the last open-tab + routed-session ID set used for `side`/`side.rest`.
    pub(crate) hot_side_hash: Cell<Option<u64>>,
    /// Last observed `(tabs, route)` version pair so opening/closing a tab between debounced
    /// flushes latches `side_rest_dirty` even if the hot set returns to its previous hash.
    pub(crate) last_seen_hot_ver: Cell<Option<(u64, u64)>>,
    /// Set whenever hot-set membership may have changed between debounced flushes, forcing the
    /// next `sync_side_restore` to re-verify `side.rest`.
    pub(crate) side_rest_dirty: Cell<bool>,
    /// Last verified 128-bit stamp of `side.rest`'s persisted non-hot sessions + `shared_open`
    /// while hydrated (`None` before first hydrated diff or after invalidation).
    pub(crate) side_rest_stamp: Cell<Option<(u64, u64)>>,
    /// `(side_version, resize_only_bumps)` baseline as of the last verified `side.rest` stamp.
    pub(crate) side_rest_ver: Cell<Option<(u64, u64)>>,
    /// `true` when a scheduled poll deferred `side` / `side.rest` persistence during an active
    /// resize drag, cleared on the first flush after drag end/cancel or on `poll_restore_now`.
    pub(crate) side_deferred: Cell<bool>,
    /// Last verified content stamps of persisted hot/cold browser tabs and favicons (`Cell`).
    pub(crate) browser_hot_stamp: Cell<Option<u64>>,
    pub(crate) browser_rest_stamp: Cell<Option<u64>>,
    pub(crate) browser_icons_stamp: Cell<Option<u64>>,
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

    /// Synchronously returns parked draft text for `key` as an owned `String`.
    pub fn draft_text_owned(&self, key: &str) -> Option<String> {
        self.drafts.get(key).map(DraftText::to_string_owned)
    }

    /// First non-blank line of parked draft `key` in O(1) without decompressing compressed drafts.
    pub fn draft_first_line(&self, key: &str) -> Option<&str> {
        self.drafts
            .get(key)
            .and_then(DraftText::first_nonblank_line)
    }

    /// Monotonic version of parked drafts, parked parts, and blob tracking (excluding unrelated
    /// `RESTORE` slot bumps such as undo saves, copies, previews, or inbox disclosures).
    #[inline]
    pub fn parked_drafts_version(&self) -> u64 {
        self.parked_drafts_rev.get().wrapping_add(self.blobs.revision)
    }

    /// Marks parked draft / blob maps as mutated without bumping the tracked `RESTORE` slot.
    #[inline]
    pub fn note_parked_drafts_changed(&self) {
        self.parked_drafts_rev.set(self.parked_drafts_rev.get().wrapping_add(1));
    }

    /// Whether active-composer draft journaling is waiting on its trailing debounce deadline.
    #[inline]
    pub fn has_pending_draft_debounce(&self) -> bool {
        self.draft_debounce.get().is_pending()
    }

    /// Whether route-switch-driven draft reconciliation is waiting on its trailing debounce deadline.
    #[inline]
    pub fn has_pending_route_draft_debounce(&self) -> bool {
        self.route_draft_debounce.get().is_pending()
    }

    /// Whether a pending debounced draft belongs to a different server than `server`.
    #[inline]
    pub fn pending_draft_server_differs(&self, server: &ServerKey) -> bool {
        self.pending_draft_server.borrow().as_ref().is_some_and(|s| s != server)
    }

    /// Clears any pending active-composer draft debounce (used when discarding the shown draft).
    #[inline]
    pub fn reset_draft_debounce(&self) {
        DraftPersistDebounce::reset(&self.draft_debounce);
        *self.pending_draft_server.borrow_mut() = None;
    }

    /// Replaces parked draft text for `key` (removing blank entries), keeping `draft_owners` intact
    /// because shell-mode and staged-attachment drafts live outside `Restore`.
    pub fn set_draft_text(&mut self, key: String, text: String) {
        if text.trim().is_empty() {
            self.drafts.remove(&key);
        } else {
            self.drafts.insert(key, DraftText::live(text));
        }
        self.note_parked_drafts_changed();
    }

    /// Removes in-memory draft text, parked parts, parked editor, and pending/unhydrated blob
    /// tracking for `key` (used on draft disposal, expiry, and tab tear).
    pub fn clear_draft_memory(&mut self, key: &str) {
        self.drafts.remove(key);
        self.parked.remove(key);
        self.edits.remove(key);
        self.draft_owners.remove(key);
        self.blobs.clear_draft(key);
        self.note_parked_drafts_changed();
    }

    #[inline]
    pub fn shown_server(&self) -> Option<&ServerKey> { self.shown_server.as_ref() }

    #[inline]
    pub fn draft_owner(&self, key: &str) -> Option<&ServerKey> { self.draft_owners.get(key) }

    /// Records the owning server for an existing-session draft (including pre-insert callers).
    pub fn set_draft_owner(&mut self, key: String, server: ServerKey) {
        if !key.starts_with("draft_") {
            self.draft_owners.insert(key, server);
        }
    }

    /// Whether draft `key` has in-flight SQLite attachment blob reads (guards Send/Queue/Steer).
    pub fn has_pending_draft_blobs(&self, key: &str) -> bool {
        self.blobs.has_pending_for(key)
    }

    /// Whether draft `key` has unhydrated stubs that have not yet been retried.
    pub fn has_retryable_unhydrated_blobs(&self, key: &str) -> bool {
        self.blobs.has_retryable_unhydrated(key)
    }

    /// Whether draft `key` has any in-flight or retained unhydrated attachment blob stubs.
    pub fn has_any_draft_blobs(&self, key: &str) -> bool {
        self.blobs.has_any_for(key)
    }

    /// Returns all in-flight and retained unhydrated `(slot, stub)` entries for `key`, sorted by slot.
    pub fn draft_stub_files(&self, key: &str) -> Vec<(usize, opencode_runtime::DehydratedFile)> {
        self.blobs.all_stub_files_slotted(key)
    }

    /// Cancels in-flight and retained unhydrated blob tracking for `key` (on discard/promote/tear).
    pub fn cancel_draft_blobs(&mut self, key: &str) -> bool {
        let changed = self.blobs.clear_draft(key);
        if changed {
            self.note_parked_drafts_changed();
        }
        changed
    }

    /// Cancels only in-flight blob reads for `key`, preserving any retained `unhydrated` stubs.
    pub fn cancel_pending_draft_blobs(&mut self, key: &str) -> bool {
        let changed = self.blobs.clear_pending(key);
        if changed {
            self.note_parked_drafts_changed();
        }
        changed
    }

    /// Transfers pending and unhydrated stubs from `from` to `to` and forwards in-flight blob
    /// arrivals when a draft tab promotes into a session.
    pub fn promote_draft_blobs(&mut self, from: &str, to: &str) {
        self.blobs.promote_draft(from, to);
        self.note_parked_drafts_changed();
    }

    pub(crate) fn has_collection_slack(&self) -> bool {
        map_has_slack(&self.drafts)
            || map_has_slack(&self.parked)
            || map_has_slack(&self.edits)
            || map_has_slack(&self.draft_owners)
            || self
                .written
                .try_borrow()
                .is_ok_and(|w| map_has_slack(&w.drafts))
            || self.blobs.has_trimmable()
            || self.undo.has_slack()
            || self.parked.values().any(Parked::has_vec_slack)
    }

    fn has_trimmable_drafts(&self) -> bool {
        let shown = self.shown.as_deref();
        self.drafts
            .iter()
            .any(|(k, d)| shown != Some(k.as_str()) && d.can_trim())
            || self
                .parked
                .iter()
                .any(|(k, p)| shown != Some(k.as_str()) && p.has_dehydratable())
            || self
                .edits
                .iter()
                .any(|(k, e)| shown != Some(k.as_str()) && e.history_len() == (0, 0))
            || self.has_collection_slack()
    }

    /// Clears cached poll stamps via `Cell` so the next [`crate::poll_restore`] performs a full
    /// rebuild and digest diff (used on forced flush / shutdown without bumping `RESTORE`).
    pub fn invalidate_cached_stamps(&self) {
        self.stamp.set(None);
        self.versions.set(None);
        self.debounce.set(PersistDebounce::Clean);
        self.draft_debounce.set(DraftPersistDebounce::Clean);
        *self.pending_draft_server.borrow_mut() = None;
        self.route_draft_debounce.set(RouteDraftDebounce::Clean);
        self.last_seen_route.set(None);
        self.preview_debounce.set(PreviewRouteDebounce::Unseen);
        self.preview_poll_stamp.set(None);
        self.exit_route_ver.set(None);
        self.full_drafts_ver.set(None);
        *self.active_draft_key.borrow_mut() = None;
        self.hot_side_hash.set(None);
        self.last_seen_hot_ver.set(None);
        self.side_rest_dirty.set(false);
        self.side_rest_stamp.set(None);
        self.side_rest_ver.set(None);
        self.side_deferred.set(false);
        self.browser_hot_stamp.set(None);
        self.browser_rest_stamp.set(None);
        self.browser_icons_stamp.set(None);
        self.drafts_stamp.set(None);
    }

    /// Forces the next [`crate::poll_restore`] to re-check every persistence group.
    pub(crate) fn invalidate_stamp(&self) {
        self.invalidate_cached_stamps();
    }

    /// The drafts whose blob files are hydrating or retained as unhydrated stubs.
    pub(crate) fn blobs_pending(&self) -> impl Iterator<Item = &String> + '_ {
        self.blobs.pending_or_unhydrated_keys()
    }

    /// Untracked pre-check whether [`crate::trim_restore`] has stale `boot_previews`, off-route/
    /// expired `copies.deferred` buffers, or (on `Maintenance` / `FullRest`) compressible drafts,
    /// confirmed dehydratable blobs, empty-undo `edits`, or collection slack to reclaim.
    pub fn has_trimmable(
        &self,
        current_route: Option<(&ServerKey, &str)>,
        clock: f64,
        force_deferred: bool,
        can_drop_boot_preview: Option<&dyn Fn(&ServerKey) -> bool>,
    ) -> bool {
        let maintenance = can_drop_boot_preview.is_some() || force_deferred;
        let stale_boot = can_drop_boot_preview.is_some_and(|can_drop| {
            self.hydrated()
                && clock.is_finite()
                && clock >= preview::BOOT_PREVIEW_TTL_SECS
                && (self.boot_previews.keys().any(|(srv, _)| can_drop(srv))
                    || (self.boot_previews.is_empty() && self.boot_previews.capacity() > 0))
        });
        stale_boot
            || self
                .copies
                .has_trimmable_deferred(current_route, clock, force_deferred)
            || (maintenance && self.has_trimmable_drafts())
    }

    /// Approximate heap bytes retained across `copies` (including `copies.deferred`),
    /// `boot_previews`, `written`, `previews`, `drafts`, `parked`, `edits`, `undo`, and
    /// `blobs`.
    ///
    /// Intentionally excludes tiny static metadata (`unread_tabs`, `unread_closed`,
    /// `inbox_server_cutoffs`, `shown`, shared `ServerKey` `Arc<str>` payloads, and
    /// `Quote::source` JSON values) and approximates private `rune::TextEdit` undo/redo step
    /// payloads at 64 B per step.
    pub fn estimated_bytes(&self) -> usize {
        self.estimated_bytes_inner(None)
    }

    /// Like [`Self::estimated_bytes`], deduplicating shared `Attachment::bytes` (`Arc<[u8]>`)
    /// and compressed `DraftText` `Arc` payloads against `seen_bytes`.
    pub fn estimated_bytes_dedup(&self, seen_bytes: &mut HashSet<usize>) -> usize {
        self.estimated_bytes_inner(Some(seen_bytes))
    }

    fn estimated_bytes_inner(&self, mut seen: Option<&mut HashSet<usize>>) -> usize {
        let written_bytes = self.written.try_borrow().map_or(0, |w| w.estimated_bytes());
        let active_key_bytes = self
            .active_draft_key
            .try_borrow()
            .ok()
            .and_then(|k| {
                k.as_ref()
                    .map(|e| e.shown.capacity().saturating_add(e.encoded.capacity()))
            })
            .unwrap_or(0);
        let mut total = self
            .copies
            .estimated_bytes()
            .saturating_add(self.undo.estimated_bytes())
            .saturating_add(self.blobs.estimated_bytes())
            .saturating_add(written_bytes)
            .saturating_add(active_key_bytes)
            .saturating_add(self.previews.estimated_bytes())
            .saturating_add(
                self.boot_previews
                    .capacity()
                    .saturating_mul(size_of::<(ServerKey, String)>() + size_of::<Vec<u8>>() + 1),
            )
            .saturating_add(
                self.drafts
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<DraftText>() + 1),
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
            )
            .saturating_add(
                self.draft_owners
                    .capacity()
                    .saturating_mul(size_of::<String>() + size_of::<ServerKey>() + 1),
            );
        for k in self.draft_owners.keys() { total = total.saturating_add(k.capacity()); }
        for ((_, id), bytes) in &self.boot_previews {
            total = total
                .saturating_add(id.capacity())
                .saturating_add(bytes.capacity());
        }
        for (k, v) in &self.drafts {
            let body = match seen.as_deref_mut() {
                Some(s) => v.resident_bytes_dedup(s),
                None => v.heap_bytes(),
            };
            total = total.saturating_add(k.capacity()).saturating_add(body);
        }
        for (k, p) in &self.parked {
            let pbytes = match seen.as_deref_mut() {
                Some(s) => p.estimated_bytes_dedup(s),
                None => p.estimated_bytes(),
            };
            total = total.saturating_add(k.capacity()).saturating_add(pbytes);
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
pub fn organize_json(
    collapsed: bool,
    expanded: &HashSet<String>,
    order: &BTreeMap<String, Vec<String>>,
) -> Value {
    // `expanded`: `Record<"<server>:<project>", boolean>`; `order`: `Record<server, id[]>`.
    let expanded_map: serde_json::Map<String, Value> = organize_expanded_sorted(expanded)
        .into_iter()
        .map(|k| (k.clone(), Value::Bool(true)))
        .collect();
    json!({ "projectsCollapsed": collapsed, "expanded": expanded_map, "order": order })
}

/// Decodes Desktop's `sidebar.organize` JSON (including legacy pre-mixed-server plain lists).
pub fn parse_organize(v: &Value) -> OrganizeState {
    let strings = |v: &Value| {
        v.as_array()
            .into_iter()
            .flatten()
            .filter_map(|s| Some(s.as_str()?.to_owned()))
            .collect::<Vec<_>>()
    };
    // Saved before servers mixed: plain lists, of the app's own server's projects.
    let own = ServerKey::SIDECAR;
    let collapsed = v["projectsCollapsed"].as_bool().unwrap_or(false);
    let expanded = match &v["expanded"] {
        Value::Object(m) => m
            .iter()
            .filter(|(_, on)| on.as_bool() == Some(true))
            .map(|(k, _)| k.clone())
            .collect(),
        list => strings(list)
            .into_iter()
            .map(|id| format!("{own}:{id}"))
            .collect(),
    };
    let order = match &v["order"] {
        Value::Object(m) => m.iter().map(|(k, ids)| (k.clone(), strings(ids))).collect(),
        Value::Array(_) => std::iter::once((own.to_owned(), strings(&v["order"]))).collect(),
        _ => BTreeMap::new(),
    };
    OrganizeState {
        collapsed,
        expanded,
        order,
    }
}
