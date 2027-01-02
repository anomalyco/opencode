//! ⌘K, ⇧⌘P, ⌘P, ⇧⌘F, ⌘O and ⇧⌘O — Desktop's "Search everything" command/file/session palette
//! (`shell/commands/{dialog,palette,search}.ts(x)`) as one Search dialog, each mode a type tab
//! under its field (`tabs.rs`); the shared root-session search index; and the
//! project/worktree/branch location switcher (`new-session/location/dialog.tsx`).
//!
//! All crate entrypoints operate on non-generic `&dyn SwitcherHost` / `&mut dyn SwitcherHost`
//! (and `&dyn ProjectSwitcherHost` / `&mut dyn ProjectSwitcherHost` in [`project`]), keeping
//! thin `H: Host + 'static` generic wrappers strictly at `rune::El` view callback boundaries.

#![forbid(unsafe_code)]

mod actions;
mod band;
mod bytes;
mod entries;
mod order;
pub mod poll;
pub mod project;
mod quick_open;
mod scope;
mod search;
pub mod search_index;
pub mod servers;
mod session_index;
pub mod shown;
mod unarchive;
pub mod view;

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::Arc;

use opencode_kit::client::Server;
use opencode_kit::model::{Project, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_search::fulltext::{Kind as FullTextKind, Snippet};
use opencode_search::query::{Highlight, HighlightEvent};
use opencode_ui::keymap::Bind;
use opencode_kit::async_task::AsyncLatest;
use opencode_ui::palette::Pal;
use opencode_ui::style::Dot;
use rune::machine::Seq;
use rune::{Chord, Cx, Direction, El, KeyEvent, RetainedRegion, TextEdit, Tx, WakeKey, Waker};

pub use actions::{close, close_with_tx, key, nav, open, open_archived_search, open_command_search, open_file_search, open_mode, open_session_search, open_with_tx, run_action};
pub(crate) use actions::{clear_query, nav_or_shortcut, prefetch, row_drag, row_key, row_pointer_move, unhide_and_close};
pub use entries::{
    ARCHIVED_SEARCH_ID, Action, COMMAND_SEARCH_ID, COMMON, COMMON_VIEW, Entry, HOME_COMMON, MATCHES, Move, RECENT, RECENT_SESSIONS, active, entries, matches, merged_roots, merged_roots_for, move_for, project_label,
    rank, target,
};
pub use poll::{fetch_live_find, poll};
pub use project::{ProjectSwitcher, ProjectSwitcherHost};
pub use quick_open::{RECENT_PROJECTS, open_quick_open};
pub use search_index::{
    Scope, SessionSearch, SessionSearchHost, find_sessions, is_building as session_search_building, poll as poll_session_search, rest as rest_session_search, search_session,
};
pub use servers::{RemoteSeed, SharedRemoteSeed};
pub use session_index::parse_session_id;
pub use unarchive::{restore_replied, restore_replied_on, unarchive};
pub use view::{dialog, highlighted, relative_time, snippet_line, snippet_line_parts, view};

/// Overlay stack identifier for the command/file/session switcher (`opencode_kernel::OverlayStack`).
pub const OVERLAY_ID: &str = "dialog.switcher";
/// Overlay stack identifier for the project/worktree/branch switcher (`opencode_kernel::OverlayStack`).
pub const PROJECT_OVERLAY_ID: &str = "dialog.project_switcher";

pub(crate) fn is_switcher_input(key: &str) -> bool {
    matches!(key, "switcher-input" | "project-switcher-input")
}

/// Combines a closing peer switcher's `(restore_composer, restore_focus)` origin with the host's
/// composer state and candidate `return_focus`, dropping either switcher's own input key so a
/// soon-to-be-unmounted search field is never saved as the restore target.
pub fn merge_restore_origin(prev: Option<(bool, Option<String>)>, composer_focused: bool, return_focus: Option<String>) -> (bool, Option<String>) {
    let (prev_composer, focus) = prev.unwrap_or((false, return_focus));
    (composer_focused || prev_composer, focus.filter(|k| !is_switcher_input(k)))
}

/// `SESSION_RESTORE_TIMEOUT_MS`: how long the dialog waits for a restore before it gives
/// control back (the request itself keeps running).
pub const RESTORE_TIMEOUT: f64 = 15.0;

/// Replaceable, cancellable per-window wake key for switcher poll timers (`b"sw_pollp"`, LSB 0).
pub(crate) const SWITCHER_POLL_WAKE_KEY: WakeKey = WakeKey::new(0x7377_5f70_6f6c_6c70);

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub enum SwitcherMode {
    #[default]
    All,
    /// Search sessions (`DialogSessionSearch`): every server's sessions, and once something is
    /// typed its archived ones too, dimmed (`shell/commands/session-search.tsx:28-42`).
    Sessions,
    /// Search commands: commands only.
    Commands,
    /// The Inbox's Archived button: archived sessions, each restored as it opens
    /// (`DialogSessionSearch archived`).
    Archived,
    /// ⌘O: every server's projects (`DialogSessionSearch projects`, without its sessions, which
    /// have a tab of their own).
    QuickOpen,
}

/// One command offered by the host catalog to the palette.
#[derive(Clone, Debug)]
pub struct PaletteCommand {
    pub id: &'static str,
    pub title: String,
    pub description: String,
    pub hint: Option<Bind>,
    pub chord: Option<Chord>,
    pub featured: bool,
}

/// One settings search entry offered by the host (non-entity, non-shortcut).
#[derive(Clone, Debug)]
pub struct PaletteSetting {
    pub id: String,
    pub title: String,
    /// Where the setting lives (e.g. `"Preferences / General"`, `"Appearance"`).
    pub where_: String,
}

/// One full-text search hit supplied by the host for the palette surface.
#[derive(Clone, Debug)]
pub struct FullTextRow {
    pub session: String,
    pub kind: FullTextKind,
    /// The message id that matched, when it belongs to the session transcript.
    pub message: Option<String>,
    pub snippet: Snippet,
    /// Additional matching rows in the same session omitted from the display.
    pub more: usize,
    /// Fallback session metadata when the session is absent from the loaded root list.
    pub fallback: Option<SessionInfo>,
}

/// A session's activity/attention/unread indicators for palette rows.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
pub struct SessionMarks {
    pub attention: bool,
    pub busy: bool,
    pub unread: bool,
}

/// Object-safe host boundary for the command/file/session palette and shared session search index.
pub trait SwitcherHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback + opencode_kernel::AppOverlays {
    fn switcher(&self) -> &Switcher;
    fn switcher_mut(&mut self) -> &mut Switcher;
    fn session_search(&self) -> &SessionSearch;
    fn session_search_mut(&mut self) -> &mut SessionSearch;

    // Sessions & projects
    fn sessions(&self) -> &[SessionInfo];
    fn session(&self, id: &str) -> Option<&SessionInfo>;
    /// Effective recency timestamp for ordering/bucketing `session` (`recent_page.active_ms`).
    fn session_active_ms(&self, session: &SessionInfo) -> i64 { session.active_ms() }
    fn push_session(&mut self, session: SessionInfo);
    fn project(&self, id: &str) -> Option<&Project>;
    fn project_for_session(&self, session: &SessionInfo) -> Option<&Project>;
    /// This client's used projects, most recently active first, and the server's others.
    fn listed_projects(&self) -> (Vec<&Project>, Vec<&Project>) { (Vec::new(), Vec::new()) }
    /// Tracked `(id, version)` pair for the host's sessions list.
    fn sessions_version(&self) -> (u64, u64);
    /// Tracked `(id, version)` pair for the host's projects list.
    fn projects_version(&self) -> (u64, u64);

    // Active route, clock & layout
    fn is_home(&self) -> bool;
    /// Whether `id` is the session currently displayed in the active route.
    fn is_session_open(&self, id: &str) -> bool;
    /// Whether `id` is open as a tab (`server == None` checks the active server).
    fn is_tab_open(&self, server: Option<&ServerKey>, id: &str) -> bool;
    fn settings_open(&self) -> bool { false }
    fn is_stage(&self) -> bool { false }
    fn home_search_active(&self) -> bool { false }
    /// Experimental › Unified search: one Search dialog with type tabs, a typed project filter and
    /// project drill-in (`tabs.rs`, `scope.rs`). Off, the palette's modes are separate dialogs.
    fn unified_search(&self) -> bool { false }
    fn view_runs(&self) -> u64 { 2 }
    /// Shared peer waker for multi-window session index builds (defaults to [`opencode_kernel::AppEnv::waker`]).
    fn peer_waker(&self) -> Option<Waker> { self.waker() }
    fn narrow_width(&self) -> f32 { 0.0 }

    // Live server & multi-server
    fn live_server(&self) -> Option<Server>;
    fn active_server(&self) -> ServerKey { ServerKey::sidecar() }
    /// The window's foreground server owning `Switcher::loaded` (defaults to
    /// [`Self::active_server`]). Hosts that temporarily check out parked servers while polling
    /// background replies override this so a parked server is not mistaken for `loaded`'s owner.
    fn foreground_server(&self) -> ServerKey { self.active_server() }
    /// Whether `a` and `b` resolve to the same server peer (alias-aware on `wasm32`).
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { a == b }
    fn server_label(&self, key: &ServerKey) -> String { key.as_str().to_owned() }
    fn server_health_failed(&self, _key: &ServerKey) -> bool { false }
    /// Snapshots of other visible servers when opening cross-server Sessions or Archived search.
    fn remote_server_seeds(&mut self, _archived: bool) -> Vec<RemoteSeed> { Vec::new() }
    /// Shared zero-clone snapshots of other visible servers when opening cross-server search.
    /// `include_used_projects` is true for the Projects tab (`⌘O`) and Search everything, which
    /// list projects.
    fn shared_remote_server_seeds(&mut self, archived: bool, _include_used_projects: bool) -> Vec<SharedRemoteSeed> {
        self.remote_server_seeds(archived).into_iter().map(SharedRemoteSeed::from).collect()
    }
    /// Shared zero-clone snapshots holding at least the newest `limit` matching root sessions per
    /// visible parked server for empty-query opening frames. Defaults to
    /// [`Self::shared_remote_server_seeds`].
    fn recent_remote_server_seeds(
        &mut self,
        archived: bool,
        include_used_projects: bool,
        _limit: usize,
    ) -> Vec<SharedRemoteSeed> {
        self.shared_remote_server_seeds(archived, include_used_projects)
    }
    fn switch_server(&mut self, _server: &ServerKey) {}
    /// Dispatches an unarchive write for `id`; returns `true` when sent to a live server.
    fn unarchive_session(&mut self, _id: String) -> bool { false }
    /// Dispatches an unarchive write for `id` on `server` without switching the active server;
    /// returns `true` when sent to a live server.
    fn unarchive_session_on(&mut self, server: &ServerKey, id: String) -> bool {
        *server == self.active_server() && self.unarchive_session(id)
    }
    /// Lists archived session `id` on `server` again at once, as the Inbox's Unarchive does (a
    /// refusal files it back); whether its write went.
    fn unarchive_row(&mut self, _server: &ServerKey, _id: &str) -> bool { false }
    fn unarchive_session_locally(&mut self, _id: &str) {}

    // Commands & settings
    fn palette_commands(&self) -> Vec<PaletteCommand> { Vec::new() }
    /// Shared cached catalog snapshot of [`Self::palette_commands`].
    fn palette_commands_arc(&self) -> Arc<[PaletteCommand]> { Arc::from(self.palette_commands()) }
    /// Monotonic revision covering host-side palette inputs (commands, keymap overrides, open
    /// tabs, workspace files, side panel tabs, settings, full-text hits, active route/server).
    /// Returning `None` disables cross-call caching of ranked palette rows.
    fn palette_data_rev(&self) -> Option<u64> { None }
    fn run_command(&mut self, id: &'static str, tx: &mut Tx);
    /// Non-entity, non-shortcut settings search entries matching `query`.
    fn palette_settings(&self, _query: &str) -> Vec<PaletteSetting> { Vec::new() }
    fn reveal_setting(&mut self, _id: &str, _tx: &mut Tx) {}

    // Workspace files
    /// Active tab key and all open side-panel tab keys for `session_id`.
    fn side_tab_keys(&self, _session_id: &str) -> Option<(Option<&str>, &[String])> { None }
    fn local_workspace_files(&self, _session_id: &str, _query: &str, _limit: usize) -> Vec<String> { Vec::new() }
    /// Fixture-mode extra files (`find_files`) and optional simulated latency in ms (`find_ms`).
    fn fixture_find(&self) -> Option<(Vec<String>, Option<f64>)> { None }
    fn ensure_workspace_files(&mut self, _session_id: &str) {}
    fn open_workspace_file(&mut self, _path: &str, _preview: bool, _line: Option<u32>, _tx: &mut Tx) {}

    // Full-text search
    fn palette_fulltext_rows(&self) -> Vec<FullTextRow> { Vec::new() }
    fn palette_indexing_history(&self) -> bool { false }

    // Lifecycle, overlays, focus & actions
    /// Prepares the shell before opening the switcher (wakes dormant command plugins, closes
    /// conflicting pickers/menus/project switcher, blurs inputs) and returns `(restore_composer,
    /// restore_focus)` to keep when dismissed, carrying a closing project switcher's saved origin
    /// instead of `return_focus` (which may point at `project-switcher-input`).
    fn before_switcher_open(&mut self, return_focus: Option<String>) -> (bool, Option<String>) { (false, return_focus) }
    /// Restores (or clears) composer focus after closing the switcher.
    fn after_switcher_close(&mut self, _restore_composer: bool) {}
    fn prefetch_session(&self, _id: &str) {}
    /// Opens session `id`, optionally opening Find at `(query, message_id)`.
    fn open_session(&mut self, id: &str, find: Option<(&str, &str)>, tx: &mut Tx);
    /// Starts a new session draft in `directory` on `server`, touching the project as used.
    fn open_project(&mut self, _server: &ServerKey, _directory: &str, _tx: &mut Tx) {}
    /// Opens a restored archived session via the Inbox path.
    fn open_inbox_session(&mut self, id: &str, tx: &mut Tx) { self.open_session(id, None, tx); }
    /// Opens a restored archived session `id` belonging to `server`.
    fn open_restored_session(&mut self, server: &ServerKey, id: &str, tx: &mut Tx) {
        if *server != self.active_server() {
            self.switch_server(server);
        }
        self.open_inbox_session(id, tx);
    }
    fn handle_shortcut(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }
    fn is_session_hidden(&self, _server: &ServerKey, _id: &str) -> bool { false }
    fn unhide_session(&mut self, _server: &ServerKey, _id: &str) {}

    // Session row visuals
    fn session_marks(&self, _id: &str) -> SessionMarks { SessionMarks::default() }
    /// Resolves [`SessionMarks`] for session `id` on another `server` without reading the active
    /// server's mark tables.
    fn remote_session_marks(&self, _server: &ServerKey, _id: &str, remote: Option<&SessionInfo>) -> SessionMarks {
        SessionMarks { unread: remote.is_some_and(SessionInfo::unread), ..SessionMarks::default() }
    }
    /// Batch-resolves [`SessionMarks`] for `ids` in one pass (object-safe default falls back to
    /// [`Self::session_marks`] per id).
    fn session_marks_batch(&self, ids: &[&str]) -> Vec<SessionMarks> {
        ids.iter().map(|id| self.session_marks(id)).collect()
    }
    fn session_avatar(&self, p: &Pal, project: Option<&Project>, name: &str, open: bool, dot: Option<Dot>) -> El;
    /// Memo invalidation token for session avatars (icon finish, icon cache version, projects version).
    fn avatar_memo_version(&self) -> u64 { 0 }
}

/// Window palette sync hook used by isolated [`RetainedRegion`] builders in [`view`].
pub trait SwitcherPalette: SwitcherHost + Sized + 'static {
    fn with_retained_palette<R>(&self, cx: &Cx<Self>, f: impl FnOnce(&Pal) -> R) -> R {
        let p = opencode_ui::palette::pal(cx.system_dark());
        f(&p)
    }
}

/// The session search's pick (`SessionSearchState`): an archived session restores before it opens.
#[derive(Clone, Debug, Default)]
pub(crate) enum Restore {
    #[default]
    Idle,
    /// Waiting for `server` to unarchive `session` before opening it, carrying any fallback
    /// `SessionInfo` fetched into `loaded` or `remotes` so closing/shrinking never loses it.
    Restoring { server: ServerKey, session: String, due: f64, fallback: Option<Box<SessionInfo>> },
    /// Dialog closed or timed out while an unarchive request for `session` on `server` was still
    /// in flight; retains only that single fallback `SessionInfo` until `restore_replied_on`
    /// lands without keeping `Switcher::needs_poll()` active.
    Detached { server: ServerKey, session: String, fallback: Box<SessionInfo> },
}

/// Tracks whether the palette is still on the frame in which it opened so heavy full-list warmup
/// (`session_snapshot`) waits until Frame 0 paints unless the user types first.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub(crate) enum OpenFrame {
    #[default]
    Ready,
    /// Opened while `view_runs() == view_run`; awaiting the first `search_index::poll` to arm its
    /// deadline against the poll's live clock (instead of a potentially stale `host.clock()`).
    PendingUnarmed { view_run: u64 },
    /// Deferred on `view_run` until `view_runs()` advances or `due` (`tx.clock()` seconds) elapses,
    /// with `OPEN_DEFER_WAKE_KEY` armed for `wake_at`.
    PendingArmed { view_run: u64, due: f64, wake_at: f64 },
}

/// A source's answer to the request that carried `attempt`; `Err` when it failed.
pub(crate) struct Reply<T> {
    pub attempt: rune::machine::Attempt,
    pub items: Result<Vec<T>, ()>,
}

/// Command/file/session palette modal lifecycle (`open` + `restore_composer` + `restore_focus` + `pointer`).
#[derive(Clone, Debug, Default, PartialEq)]
pub enum SwitcherPhase {
    #[default]
    Closed,
    Open {
        restore_composer: bool,
        /// Non-composer control focused before the palette opened, restored via `Tx::return_focus`.
        restore_focus: Option<String>,
        /// The pointer's last point on a row: only a pointer that moved takes a row
        /// (`onMouseMove`'s movement check).
        pointer: Option<[f32; 2]>,
    },
    /// Closed while synchronously dispatching a picked command (`Action::Command`), carrying
    /// whether the composer had focus before the palette opened so dialogs or palette modes
    /// launched by that command hand focus back on dismiss (`packages/app/src/shell/commands/palette.ts:210-219`,
    /// `packages/ui/src/context/dialog-machine.ts:20-27,167-181,229-253`,
    /// `packages/ui/src/context/dialog.tsx:126-133,246-247,258-287`).
    Dispatching {
        restore_composer: bool,
        restore_focus: Option<String>,
    },
}

#[derive(Default)]
pub struct Switcher {
    pub phase: SwitcherPhase,
    pub mode: SwitcherMode,
    pub search: TextEdit,
    /// The project the search is narrowed to (`scope.rs`), kept from tab to tab.
    pub(crate) filter: Option<scope::ProjectFilter>,
    /// Explicit inline project-filter picker state (`scope.rs`), saving the prior tab and query.
    pub(crate) pick: Option<scope::Pick>,
    /// The lit row: the first until the keys or the pointer choose one, and the first again
    /// for each new query (`SearchList`).
    pub(crate) active: Highlight,
    /// Sessions the server found while this was open, kept for later keystrokes
    /// (`SessionSourceState.loaded`).
    pub loaded: Vec<SessionInfo>,
    /// Which rows the dialog builds (`band`).
    pub(crate) band: band::Band,
    pub(crate) order: RefCell<order::Order>,
    pub(crate) seq: Seq,
    /// The server's sessions for the query, and the folder's files (`file.searchFiles`), each a
    /// source machine (`search.rs`).
    pub(crate) sessions: search::Source<()>,
    pub(crate) files: search::Source<String>,
    pub(crate) fetch: AsyncLatest<Reply<SessionInfo>>,
    pub(crate) files_fetch: AsyncLatest<Reply<String>>,
    /// The fixture's answer to the file query and when it lands (its `find_ms`, as a server's).
    pub(crate) fixture_find: Option<(f64, Reply<String>)>,
    /// What the list shows while its searches run (`shown.rs`).
    pub(crate) shown: shown::Shown,
    pub(crate) restore: Restore,
    /// The other servers' session sources while it searches sessions (`servers.rs`).
    pub(crate) remotes: Vec<servers::Remote>,
    /// Loading phase of [`Self::remotes`] (`servers.rs`).
    pub(crate) remote_seeds: servers::RemoteSeeds,
    /// Opening-frame deferral state for [`search_index::poll`].
    pub(crate) open_frame: OpenFrame,
    /// Earliest active deadline owned by [`poll::poll`].
    pub(crate) poll_wake_due: Cell<Option<f64>>,
    /// Active settle deadline owned by [`search_index::poll`].
    pub(crate) index_wake_due: Cell<Option<f64>>,
    /// Earliest deadline currently armed on this window's `Tx` under [`SWITCHER_POLL_WAKE_KEY`].
    pub(crate) armed_wake: Cell<Option<f64>>,
    /// The session last prefetched since it opened ([`prefetch`]).
    pub(crate) prefetched: RefCell<Option<String>>,
    /// Monotonic revision bumped whenever `loaded` merges server hits or searches reset.
    pub(crate) loaded_rev: u64,
    /// Monotonic revision bumped whenever `files` settles (answer, error, timeout) or searches reset.
    pub(crate) files_settled_rev: u64,
    /// Cached ranked and presented entries keyed on `(query, mode, data_rev / versions)` so
    /// `poll` and `view::dialog` share one ranking pass per frame.
    pub(crate) matches_cache: RefCell<entries::MatchesCache>,
    /// Cached full-text rows keyed on `host.palette_data_rev()` so `session_matches`, `dialog`,
    /// and every `build_section_rows` retained region share one `Arc<[FullTextRow]>`.
    pub(crate) fulltext_cache: RefCell<Option<(u64, Arc<[FullTextRow]>)>>,
    /// Per-section isolated retained boundaries for switcher rows (sticky headings stay outside).
    pub(crate) section_regions: [RetainedRegion; 6],
    /// Scoped per-section `SessionMarks` lookup map populated via `session_marks_batch` during
    /// `view::build_section_rows` and cleared on exit by [`MarksCacheGuard`].
    pub(crate) marks_cache: RefCell<Option<HashMap<String, SessionMarks>>>,
}

impl Switcher {
    pub fn is_open(&self) -> bool {
        matches!(self.phase, SwitcherPhase::Open { .. })
    }

    /// In unified search, a leading `>` enters VS Code-style command mode (outside the explicit project picker).
    pub(crate) fn command_query(&self, unified: bool) -> Option<&str> {
        if !unified || self.pick.is_some() {
            return None;
        }
        self.search.text.trim_start().strip_prefix('>').map(str::trim)
    }

    /// Whether the unified dialog is currently in `>` command mode.
    pub fn is_command_mode(&self, unified: bool) -> bool {
        self.command_query(unified).is_some()
    }

    /// Whether the unified dialog is currently showing the inline project-filter picker.
    pub fn is_picking_project(&self, unified: bool) -> bool {
        unified && (self.pick.is_some() || scope::inline_token_in(self).is_some())
    }

    /// True when the switcher is open, has a pending fixture find or active archive-restore timer,
    /// or still holds an armed [`SWITCHER_POLL_WAKE_KEY`] timer to cancel or resync.
    pub fn needs_poll(&self) -> bool {
        self.is_open()
            || self.fixture_find.is_some()
            || matches!(self.restore, Restore::Restoring { .. })
            || self.armed_wake.get().is_some()
    }

    #[inline]
    pub(crate) fn set_poll_wake(&self, due: Option<f64>, tx: &mut Tx) {
        self.poll_wake_due.set(due.filter(|d| d.is_finite()));
        self.sync_poll_wake(tx);
    }

    #[inline]
    pub(crate) fn set_index_wake(&self, due: Option<f64>, tx: &mut Tx) {
        self.index_wake_due.set(due.filter(|d| d.is_finite()));
        self.sync_poll_wake(tx);
    }

    fn sync_poll_wake(&self, tx: &mut Tx) {
        let due = match (self.poll_wake_due.get(), self.index_wake_due.get()) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        };
        if let Some(at) = due.filter(|d| d.is_finite()) {
            let clock = tx.clock();
            if self.armed_wake.get().is_some_and(|prev| prev > clock && prev.to_bits() == at.to_bits()) {
                return;
            }
            self.armed_wake.set(Some(at));
            tx.wake_at_key(SWITCHER_POLL_WAKE_KEY, at);
            return;
        }
        if self.armed_wake.take().is_some() {
            tx.cancel_wake(SWITCHER_POLL_WAKE_KEY);
        }
    }

    pub fn set_waker(&mut self, waker: Waker) {
        self.fetch = AsyncLatest::new(waker.clone());
        self.files_fetch = AsyncLatest::new(waker);
    }

    /// The keys highlight row `key`.
    pub fn activate(&mut self, key: String) {
        self.active.set(key);
    }

    /// The pointer moved on row `key` to `at`, in window points (`SearchList`'s `onMouseMove`):
    /// only a moving pointer takes the row, so rows the keys, the wheel or late results carry
    /// under a still one leave the highlight alone. True when the highlight changed.
    pub fn point(&mut self, key: &str, at: [f32; 2]) -> bool {
        let SwitcherPhase::Open { pointer, .. } = &mut self.phase else {
            return false;
        };
        if pointer.replace(at) == Some(at) || self.active.pointed(key) {
            return false;
        }
        self.active.step(HighlightEvent::Pointer(key.to_owned()));
        true
    }

    /// The field's text changed: the list starts again from its first row.
    pub fn query_changed(&mut self) {
        self.active.step(HighlightEvent::QueryChanged);
    }

    pub fn query(&self) -> &str {
        self.search.text.trim()
    }

    pub fn restore_composer(&self) -> bool {
        match &self.phase {
            SwitcherPhase::Open { restore_composer, .. } | SwitcherPhase::Dispatching { restore_composer, .. } => *restore_composer,
            SwitcherPhase::Closed => false,
        }
    }

    pub fn restore_origin(&self) -> Option<(bool, Option<String>)> {
        match &self.phase {
            SwitcherPhase::Open { restore_composer, restore_focus, .. }
            | SwitcherPhase::Dispatching { restore_composer, restore_focus } => Some((*restore_composer, restore_focus.clone())),
            SwitcherPhase::Closed => None,
        }
    }

    pub fn loaded(&self) -> &[SessionInfo] {
        &self.loaded
    }

    /// The typed query's session search failed (`selectPaletteSearchFailed`).
    pub(crate) fn failed_now(&self) -> bool {
        self.sessions.failed() && self.sessions.query() == Some(self.query())
    }

    fn reset_searches(&mut self) {
        self.fetch.cancel();
        self.files_fetch.cancel();
        self.fixture_find = None;
        self.poll_wake_due.set(None);
        if !self.is_open() {
            self.index_wake_due.set(None);
        }
        self.sessions = search::Source::default();
        self.files = search::Source::default();
        self.loaded_rev = self.loaded_rev.wrapping_add(1);
        self.files_settled_rev = self.files_settled_rev.wrapping_add(1);
        self.matches_cache.get_mut().clear();
        *self.fulltext_cache.get_mut() = None;
        *self.marks_cache.get_mut() = None;
        self.restore = match std::mem::take(&mut self.restore) {
            Restore::Restoring { server, session, fallback: Some(fallback), .. }
            | Restore::Detached { server, session, fallback } => Restore::Detached { server, session, fallback },
            Restore::Idle | Restore::Restoring { fallback: None, .. } => Restore::Idle,
        };
    }
}

/// Percent-encodes a query parameter's value.
pub fn encode(s: &str) -> String {
    opencode_search::query::percent_encode(s)
}

// --- Shared pure display/path helpers ---

pub(crate) fn ui_direction() -> Direction {
    match opencode_i18n::direction() {
        opencode_i18n::Direction::Ltr => Direction::Ltr,
        opencode_i18n::Direction::Rtl => Direction::Rtl,
    }
}

pub(crate) fn title_of(s: &SessionInfo) -> String {
    opencode_ui::style::single_line_title(&s.title, opencode_i18n::t!("rune.session.untitled")).into_owned()
}

pub(crate) fn project_or_dir(project: Option<&Project>, dir: &str) -> String {
    project.map(|p| p.name.clone()).unwrap_or_else(|| opencode_kit::path::basename(dir).to_owned())
}

pub(crate) fn clean_dir(raw: &str) -> String {
    opencode_kit::path::trim(raw.trim()).to_owned()
}

pub(crate) fn folder_name(dir: &str) -> String {
    Some(opencode_kit::path::basename(dir)).filter(|n| !n.is_empty()).unwrap_or(dir).to_owned()
}

pub fn is_automation(title: &str) -> bool {
    title.starts_with("flow:")
}

/// Inserts `item` into `out`, keeping at most the `limit` smallest elements according to `cmp`
/// in ascending `cmp` order (pass a descending comparator for top-K).
#[inline]
pub fn insert_top_k<T>(out: &mut Vec<T>, limit: usize, item: T, cmp: impl Fn(&T, &T) -> std::cmp::Ordering) {
    if limit == 0 {
        return;
    }
    if out.len() == limit && cmp(&item, &out[limit - 1]) != std::cmp::Ordering::Less {
        return;
    }
    let pos = out.partition_point(|cur| cmp(cur, &item) != std::cmp::Ordering::Greater);
    if out.len() == limit {
        out.pop();
    }
    out.insert(pos, item);
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn step_list_nav<T>(
    rows: &[T],
    lit: Option<&str>,
    mv: Move,
    scroll_id: &str,
    row_prefix: &str,
    key_of: impl Fn(&T) -> &str,
    section_of: impl Fn(&T) -> &str,
    tx: &mut Tx,
) -> Option<(usize, String)> {
    let from = rows.iter().position(|r| Some(key_of(r)) == lit).unwrap_or(0);
    let sections: Vec<&str> = rows.iter().map(section_of).collect();
    let i = target(&sections, from, mv)?;
    let key = key_of(&rows[i]).to_owned();
    tx.instant();
    if i == 0 {
        tx.scroll_to_y(scroll_id, 0.0);
    } else {
        tx.scroll_into_view_in(scroll_id, format!("{row_prefix}{key}"));
    }
    Some((i, key))
}

pub(crate) fn search_fold() -> rune_kit::search::Fold {
    rune_kit::search::Fold::for_language(opencode_i18n::locale().tag())
}

fn empty_fulltext() -> Arc<[FullTextRow]> {
    static EMPTY: std::sync::OnceLock<Arc<[FullTextRow]>> = std::sync::OnceLock::new();
    Arc::clone(EMPTY.get_or_init(|| Arc::from(Vec::new())))
}

/// Returns the current palette full-text rows shared via `Arc<[FullTextRow]>`, cached per
/// `host.palette_data_rev()` and short-circuited to an empty slice when `q` is blank.
pub(crate) fn fulltext_rows_cached(host: &dyn SwitcherHost, q: &str) -> Arc<[FullTextRow]> {
    if q.trim().is_empty() {
        return empty_fulltext();
    }
    let Some(rev) = host.palette_data_rev() else {
        return Arc::from(host.palette_fulltext_rows());
    };
    let sw = host.switcher();
    if let Some((cached_rev, rows)) = sw.fulltext_cache.borrow().as_ref()
        && *cached_rev == rev
    {
        return Arc::clone(rows);
    }
    let built: Arc<[FullTextRow]> = Arc::from(host.palette_fulltext_rows());
    *sw.fulltext_cache.borrow_mut() = Some((rev, Arc::clone(&built)));
    built
}

pub(crate) struct MarksCacheGuard<'a>(&'a RefCell<Option<HashMap<String, SessionMarks>>>);

impl Drop for MarksCacheGuard<'_> {
    fn drop(&mut self) {
        *self.0.borrow_mut() = None;
    }
}

/// Precomputes `SessionMarks` for visible session rows in one `session_marks_batch` call and
/// clears the cache automatically when the returned guard drops.
pub(crate) fn begin_marks_cache<'a>(host: &'a dyn SwitcherHost, ids: &[&str]) -> MarksCacheGuard<'a> {
    let values = host.session_marks_batch(ids);
    let mut map = HashMap::with_capacity(ids.len());
    for (id, marks) in ids.iter().zip(values) {
        map.insert((*id).to_owned(), marks);
    }
    let cell = &host.switcher().marks_cache;
    *cell.borrow_mut() = Some(map);
    MarksCacheGuard(cell)
}

/// Reads `id`'s `SessionMarks` from the active section batch cache when present, else falls back
/// to `host.session_marks(id)`.
pub(crate) fn cached_session_marks(host: &dyn SwitcherHost, id: &str) -> SessionMarks {
    if let Some(marks) = host.switcher().marks_cache.borrow().as_ref().and_then(|m| m.get(id).copied()) {
        return marks;
    }
    host.session_marks(id)
}
