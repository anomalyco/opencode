//! `@` in the composer: Desktop's context popover (`composer/editor/interaction.ts`,
//! `suggestions/machine.ts`, `composer/model.ts`). Typing `@` after a space or at the start
//! opens a list of skills, subagents, sessions and the server's file search; picking one puts
//! an atomic pill in the text, and sending turns the pills into the prompt's `agents`, `skills`
//! and `files` and session tokens (`composer/request.ts`, `prompt-parts.ts`). Whether the list
//! is open, and its query and highlight, are owned by the host's suggestion machine; the server's
//! searches for it are [`search`]'s.

#![forbid(unsafe_code)]

use std::cell::RefCell;
use std::collections::HashMap;

use opencode_kit::client::{Request, Server};
use opencode_kit::model::{Model, SessionInfo};
use opencode_kit::servers::ServerKey;
use opencode_search::path_index::LivePaths;
use rune::machine::{Attempt, Seq};
use rune::{KeyEvent, PointerPress, TextEdit, Tx, Waker};
use serde_json::Value;

pub mod attachment;
pub mod badge;
mod bytes;
pub mod directory;
mod fuzzysort;
pub mod index;
pub mod list;
mod popover;
pub mod refs;
pub mod search;
mod search_runtime;
pub mod wire;

pub use attachment::{AttachedItem, active_mention_range, attachment_mention_labels, insert_attachment_mention, remove_attachment_pills};
pub use badge::{bubble, bubble_text, echo, echo_mentions, echo_wire_mentions, kind_of, mention_title, open_mentioned};
pub use index::{CatalogStamp, SessionsStamp, mention_items, mention_items_shared, mention_sessions, merged_roots, shown_mention};
pub use popover::view;
pub use refs::{ContextMenuItem, ContextMenuSpec, open_session_chip_menu, session_ref_of};
pub(crate) use search_runtime::parse_session_id_word;
pub use search_runtime::{poll, sync_search};
pub use wire::{Wire, context_input, mention_wire, whole_file_input, wire};

use list::data_list;
use search_runtime::FetchSlot;

/// Session rows: Desktop shows at most 5 (`composer/model.ts:405`).
pub(crate) const SESSIONS: usize = 5;
/// The server's default `limit` for `/api/fs/find`.
pub(crate) const FILE_LIMIT: usize = 50;
/// Hard cap on server-found sessions cached per server in `ServerMentions::found`.
pub(crate) const MAX_FOUND_PER_SERVER: usize = 128;
/// Non-kept sessions retained in `ServerMentions::found` after a quiet maintenance sweep.
const MAINTENANCE_CLOSED_FOUND: usize = 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A prompt attachment (image, PDF, or path-referenced file) ready for inline `@` mention.
    Attachment,
    Skill,
    Agent,
    Session,
    /// A project reference (`/api/reference`), mentioned as its folder.
    Reference,
    File,
    Project,
    Model,
    /// The model a subagent runs on, offered in place of files.
    SubagentModel,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Item {
    /// `kind:value`, also the pill's id: `skill:<id>`, `agent:<name>`, `session:<id>`,
    /// `file:<path>`, or `catalog:<serialized snapshot>`.
    pub key: String,
    pub kind: Kind,
    pub label: String,
    pub description: String,
    /// The pill's text.
    pub content: String,
    /// A file open in the session's side tabs (Desktop's `recent`), which the query filters.
    pub recent: bool,
}

/// `/api/reference`'s shown references (`composer/model.ts:181-200`).
#[derive(Clone, Debug, PartialEq)]
pub struct Reference {
    pub name: String,
    pub path: String,
    /// Its own, or where it comes from: the git repository or the local folder.
    pub description: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Skill {
    pub id: String,
    pub name: String,
    pub description: String,
}

/// Callback invoked when a context menu item is chosen (or `None` when dismissed).
pub type ContextMenuPick = Box<dyn FnOnce(&mut dyn MentionsHost, Option<&str>, &mut Tx) + 'static>;

/// A server+directory's subagents, skills and references, each `None` when its read failed.
type Catalog = (ServerKey, String, Attempt, Option<Vec<(String, String)>>, Option<Vec<Skill>>, Option<Vec<Reference>>);
type FilesReply = (ServerKey, String, Attempt, Option<Vec<String>>);
type SessionsReply = (ServerKey, String, Attempt, Option<Vec<SessionInfo>>);
type SamePeer<'a> = dyn Fn(&ServerKey, &ServerKey) -> bool + 'a;
fn exact_peer(a: &ServerKey, b: &ServerKey) -> bool { a == b }

/// Object-safe host boundary for the `@` mentions popover, search polling, mention badges, and
/// session chips.
pub trait MentionsHost: opencode_kernel::AppEnv + opencode_kernel::AppFeedback {
    /// None keeps the original menu. A catalog version also invalidates cached results.
    fn catalog_stamp(&self) -> Option<CatalogStamp> { None }
    fn mention_projects(&self) -> &[opencode_kit::model::Project] { &[] }
    fn mention_models(&self, _subagents: bool) -> Box<dyn Iterator<Item = &Model> + '_> { Box::new(std::iter::empty()) }
    fn project_image(&self, _directory: &str, _dark: bool) -> Option<rune::Pixels> { None }
    fn mentions(&self) -> &Mentions;
    fn mentions_mut(&mut self) -> &mut Mentions;

    /// Active server key that mention catalogs and search results belong to.
    fn server_key(&self) -> ServerKey { ServerKey::sidecar() }
    /// Whether `a` and `b` identify the same live server peer (hosts with aliased peer keys may
    /// override this to compare canonical peers).
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool { a == b }

    fn session_refs(&self) -> &refs::Lookups;
    fn composer(&self) -> &TextEdit;
    fn composer_mut(&mut self) -> &mut TextEdit;

    /// The composer's directory: the active session's, or where a new draft starts.
    fn active_directory(&self) -> String;
    /// The server's home folder, for `~` in a `/cd` path.
    fn directory_home(&self, directory: &str) -> String;
    /// Metadata for session `id`, if loaded.
    fn session_info(&self, id: &str) -> Option<&SessionInfo>;
    /// All loaded session metadata.
    fn sessions(&self) -> &[SessionInfo];
    /// Effective clamped recency timestamp for ordering `session` (`recent_page.active_ms`).
    fn session_active_ms(&self, session: &SessionInfo) -> i64 { session.active_ms() }
    /// Whether session `id` is currently running (used for session chips).
    fn is_session_live(&self, _id: &str) -> bool { false }
    /// Project ID associated with `dir`, if any.
    fn project_id_at(&self, _dir: &str) -> Option<String> { None }
    /// Display label for `session`'s project (defaults to directory basename).
    fn project_label(&self, session: &SessionInfo) -> String { opencode_kit::path::basename(&session.directory).to_owned() }
    /// Whether `id` is currently open in a session tab.
    fn is_session_tab_open(&self, _id: &str) -> bool { false }
    /// Cache-invalidation stamp for loaded sessions, projects, and tabs.
    fn sessions_stamp(&self) -> SessionsStamp { SessionsStamp::default() }
    /// Monotonic version stamp `(side_strip_stamp, attach_queue_ver, composer_ver)` guarding
    /// [`Self::side_tab_keys`] (including resolved panel root, plugin surfaces, and tracked
    /// provider reads) and [`Self::mention_attachments`]. Returning `(0, 0, 0)` disables
    /// stamp-gated fast-hit caching and always queries both hooks.
    fn context_stamp(&self) -> (u64, u64, u64) { (0, 0, 0) }
    /// Side-region tab keys `(strip_keys, active_key)` for the routed session, used to surface
    /// open `"file:"` tabs as recent mentions via `opencode_search::file_rank::file_tab_path`.
    fn side_tab_keys(&self) -> Option<(Vec<String>, Option<String>)> { None }

    /// Live OpenCode server connection for `/api/agent`, `/api/skill`, `/api/reference`,
    /// `/api/fs/find`, and `/api/session` searches.
    fn live_server(&self) -> Option<Server> { None }
    /// Sends a background read request (such as `Request::Lookup` or `Request::Info`).
    fn send_request(&self, _req: Request) {}
    /// Inserts placeholder or found `SessionInfo` before navigating to an unloaded session.
    fn push_session_info(&mut self, _info: SessionInfo) {}
    /// Requests metadata for an unloaded session `id` (defaults to `Request::Info`).
    fn fetch_session_info(&self, id: &str) { self.send_request(Request::Info(id.to_owned())); }

    /// Opens session `id` (invoked when a session mention badge is pressed).
    fn open_session(&mut self, id: &str, tx: &mut Tx);
    /// Opens a right-click context menu at `press`, invoking `on_pick` with the selected item id
    /// (or `None` when dismissed).
    fn open_context_menu(&mut self, _spec: ContextMenuSpec, _press: PointerPress, _tx: &mut Tx, _on_pick: ContextMenuPick) {}
    /// Whether picking a popover row should focus the composer.
    fn auto_focus_composer(&self, tx: &Tx) -> bool { !opencode_ui::style::touch_controls() || tx.by_keys() }

    /// The open `@` context popover's query (`None` when closed).
    fn mention_query(&self) -> Option<&str>;
    /// The highlighted row key in the open `@` context popover.
    fn mention_active(&self) -> Option<&str>;
    /// Reconciles suggestion highlight and auto-close rules after mention search results land.
    fn refresh_suggestions(&mut self, tx: &mut Tx);
    /// Pointer moved over suggestion row `key`.
    fn suggest_pointed(&mut self, key: &str, tx: &mut Tx);
    /// User picked suggestion row `key`.
    fn suggest_pick(&mut self, key: &str, tx: &mut Tx);
    /// Search input used by [`list::suggest_search`] (commands menu and prompt history).
    fn suggest_search_mut(&mut self) -> &mut TextEdit { &mut self.mentions_mut().scratch_search }
    /// Search input text changed in [`list::suggest_search`].
    fn suggest_query(&mut self, _tx: &mut Tx) {}
    /// Key event in [`list::suggest_search`] or while the mentions popover is open.
    fn suggest_key(&mut self, _ev: &KeyEvent, _tx: &mut Tx) -> bool { false }
    /// Opens the `@` mentions popover in the host's suggestion machine.
    fn open_mentions_popover(&mut self, _tx: &mut Tx) {}
    /// Dismisses the active suggestion popover in the host's suggestion machine.
    fn dismiss_suggestions(&mut self, _tx: &mut Tx) {}
    /// Current prompt attachments available for `@` mentioning (`opencode#68157`).
    fn mention_attachments(&self) -> Vec<AttachedItem> { Vec::new() }
    /// Plugin-contributed `@` mention items for `query` (capped to 32 items by the host).
    fn plugin_mention_items(&self, _query: &str) -> Vec<Item> { Vec::new() }
    /// Called after [`pick`] inserts a mention pill into the composer.
    fn on_mention_inserted(&mut self, _item: &Item) {}
}

#[derive(Default)]
struct ServerMentions {
    /// Subagents (`mode != primary`, not hidden) by name, with their descriptions.
    agents: Vec<(String, String)>,
    /// Directory that `agents` were fetched for on this server (`None` before a live read or for fixtures).
    agents_directory: Option<String>,
    skills: Vec<Skill>,
    /// Directory that `skills` were fetched for on this server (`None` before a live read or for fixtures).
    skills_directory: Option<String>,
    references: Vec<Reference>,
    /// Directory that `references` were fetched for on this server (`None` before a live read or for fixtures).
    references_directory: Option<String>,
    /// Whose `agents`, `skills`, and `references` these are.
    catalog: search::Catalog,
    /// Sessions the server found for a query's first word.
    found: Vec<SessionInfo>,
}

#[derive(Default)]
pub struct Mentions {
    /// Server-scoped catalogs and session search matches so identical directory paths never bleed
    /// across servers.
    by_server: HashMap<ServerKey, ServerMentions>,
    catalog_fetch: FetchSlot<Catalog>,
    /// Server targeted by the currently pending `catalog_fetch`, if any.
    catalog_server: Option<ServerKey>,
    /// The open list's file and session searches, scoped to `search_server` and `search_directory`.
    pub search: search::Search,
    search_server: Option<ServerKey>,
    search_directory: Option<String>,
    pub seq: Seq,
    files_fetch: FetchSlot<FilesReply>,
    sessions_fetch: FetchSlot<SessionsReply>,
    /// The `/cd` directory list's search, over a literal path.
    pub directory: directory::State,
    /// The fixture's files, searched locally.
    pub file_index: Vec<String>,
    fixture_paths: RefCell<LivePaths>,
    /// What the rows are matched against, kept until what they come from changes.
    pub(crate) cache: RefCell<index::Cache>,
    /// Fallback search input for hosts that don't override [`MentionsHost::suggest_search_mut`].
    scratch_search: TextEdit,
}

impl Mentions {
    pub fn set_waker(&mut self, waker: Waker) {
        self.catalog_fetch.set_waker(waker.clone());
        self.files_fetch.set_waker(waker.clone());
        self.sessions_fetch.set_waker(waker.clone());
        self.directory.set_waker(waker.clone());
        self.fixture_paths.get_mut().set_waker(waker);
    }

    /// Cached subagents for `server` scoped to `directory` so subagents never bleed across projects.
    pub fn agents_for(&self, server: &ServerKey, directory: &str) -> &[(String, String)] { self.agents_for_matching_dyn(server, directory, &exact_peer) }
    /// Cached skills for `server` scoped to `directory` so skills never bleed across projects.
    pub fn skills_for(&self, server: &ServerKey, directory: &str) -> &[Skill] { self.skills_for_matching_dyn(server, directory, &exact_peer) }
    /// Cached references for `server` scoped to `directory` so references never bleed across projects.
    pub fn references_for(&self, server: &ServerKey, directory: &str) -> &[Reference] { self.references_for_matching_dyn(server, directory, &exact_peer) }

    #[inline] pub(crate) fn agents_for_matching(&self, server: &ServerKey, directory: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> &[(String, String)] { self.agents_for_matching_dyn(server, directory, &same_peer) }
    #[inline(never)] fn agents_for_matching_dyn(&self, server: &ServerKey, directory: &str, same_peer: &SamePeer<'_>) -> &[(String, String)] {
        find_peer(&self.by_server, server, same_peer, &|s: &ServerMentions| s.agents_directory.as_deref() == Some(directory)).map_or(&[], |s| s.agents.as_slice())
    }
    #[inline] pub fn skills_for_matching(&self, server: &ServerKey, directory: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> &[Skill] { self.skills_for_matching_dyn(server, directory, &same_peer) }
    #[inline(never)] fn skills_for_matching_dyn(&self, server: &ServerKey, directory: &str, same_peer: &SamePeer<'_>) -> &[Skill] {
        find_peer(&self.by_server, server, same_peer, &|s: &ServerMentions| s.skills_directory.as_deref() == Some(directory)).map_or(&[], |s| s.skills.as_slice())
    }
    #[inline] pub(crate) fn references_for_matching(&self, server: &ServerKey, directory: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> &[Reference] { self.references_for_matching_dyn(server, directory, &same_peer) }
    #[inline(never)] fn references_for_matching_dyn(&self, server: &ServerKey, directory: &str, same_peer: &SamePeer<'_>) -> &[Reference] {
        find_peer(&self.by_server, server, same_peer, &|s: &ServerMentions| s.references_directory.as_deref() == Some(directory)).map_or(&[], |s| s.references.as_slice())
    }

    pub(crate) fn fixture_agents(&self, server: &ServerKey) -> &[(String, String)] { self.by_server.get(server).filter(|s| s.agents_directory.is_none()).map_or(&[], |s| &s.agents) }
    pub fn fixture_skills(&self, server: &ServerKey) -> &[Skill] { self.by_server.get(server).filter(|s| s.skills_directory.is_none()).map_or(&[], |s| &s.skills) }
    pub(crate) fn fixture_references(&self, server: &ServerKey) -> &[Reference] { self.by_server.get(server).filter(|s| s.references_directory.is_none()).map_or(&[], |s| &s.references) }

    /// A session the `@` search found on `server`.
    pub fn found_session(&self, server: &ServerKey, id: &str) -> Option<&SessionInfo> { self.found_session_matching_dyn(server, id, &exact_peer) }

    /// Like [`Self::found_session`], matching equivalent peer keys via `same_peer`.
    #[inline] pub fn found_session_matching(&self, server: &ServerKey, id: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Option<&SessionInfo> { self.found_session_matching_dyn(server, id, &same_peer) }
    #[inline(never)] fn found_session_matching_dyn(&self, server: &ServerKey, id: &str, same_peer: &SamePeer<'_>) -> Option<&SessionInfo> {
        self.by_server
            .get(server)
            .and_then(|s| s.found.iter().find(|info| info.id == id))
            .or_else(|| self.by_server.iter().filter(|(k, _)| *k != server && same_peer(k, server)).find_map(|(_, s)| s.found.iter().find(|info| info.id == id)))
    }

    /// All sessions found by `@` session searches on `server`.
    pub fn found_sessions(&self, server: &ServerKey) -> &[SessionInfo] { self.by_server.get(server).map_or(&[], |s| &s.found) }

    #[inline] pub(crate) fn found_sessions_matching(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> &[SessionInfo] { self.found_sessions_matching_dyn(server, &same_peer) }
    #[inline(never)] fn found_sessions_matching_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> &[SessionInfo] {
        find_peer(&self.by_server, server, same_peer, &|s: &ServerMentions| !s.found.is_empty()).map_or(&[], |s| s.found.as_slice())
    }

    #[inline] pub(crate) fn catalog_needs_read(&self, server: &ServerKey, directory: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.catalog_needs_read_dyn(server, directory, &same_peer) }
    #[inline(never)] fn catalog_needs_read_dyn(&self, server: &ServerKey, directory: &str, same_peer: &SamePeer<'_>) -> bool {
        !self.by_server.iter().any(|(k, s)| {
            same_peer(k, server)
                && matches!(&s.catalog, search::Catalog::Reading { directory: d, .. } | search::Catalog::Read { directory: d } | search::Catalog::Failed { directory: d } if d == directory)
        })
    }

    /// Fixture data in the server's shapes: `agent_list` as `/api/agent`, `skills` as `/api/skill`.
    pub fn load(&mut self, fixture: &Value) {
        let entry = self.by_server.entry(ServerKey::sidecar()).or_default();
        entry.agents = subagents(&fixture["agent_list"]);
        entry.agents_directory = None;
        entry.skills = skills(&fixture["skills"]);
        entry.skills_directory = None;
        entry.references = references(&fixture["references"]);
        entry.references_directory = None;
        self.file_index = found_paths(&fixture["files"]);
        self.fixture_paths.get_mut().changed(self.file_index.iter().map(|p| shown_path(p)).collect());
        *self.cache.get_mut() = Default::default();
    }

    /// Searches the local fixture path index for up to `limit` paths matching `q`.
    pub fn local_paths(&self, q: &str, limit: usize) -> Vec<String> {
        self.fixture_paths.borrow().query(q, limit)
    }

    /// Which fixture path index answers: changes when one lands.
    pub fn paths_version(&self) -> u64 {
        self.fixture_paths.borrow().version()
    }

    /// Closes active file and session searches (`search::Event::Closed`).
    pub fn close_search(&mut self) {
        search::step(&mut self.seq, &mut self.search, search::Event::Closed);
        self.files_fetch.cancel();
        self.sessions_fetch.cancel();
        self.search_server = None;
        self.search_directory = None;
    }

    /// True when no `@` or `/cd` search is active and no background fetch or catalog read is pending.
    pub fn is_idle(&self) -> bool {
        matches!(self.search, search::Search::Closed) && matches!(self.directory.search, search::Search::Closed)
            && !(self.files_fetch.is_pending() || self.sessions_fetch.is_pending() || self.catalog_fetch.is_pending() || self.directory.is_pending())
            && !self.by_server.values().any(|s| matches!(s.catalog, search::Catalog::Reading { .. }))
    }

    /// Clears the cached mention-list projection.
    pub fn invalidate_cache(&mut self) {
        *self.cache.get_mut() = Default::default();
    }

    /// Marks `server`'s (and any equivalent peer's) cached `/api/agent` + `/api/skill` +
    /// `/api/reference` catalog stale when `agent.updated`, `skill.updated`, `reference.updated`,
    /// or `Incoming::Reconnected` arrives (`packages/client/src/solid/data.ts:1522-1540, 1569-1571, 2541-2544`).
    #[inline] pub fn invalidate_catalog(&mut self, server: &ServerKey, dir: Option<&str>, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) { self.invalidate_catalog_dyn(server, dir, &same_peer) }
    #[inline(never)] fn invalidate_catalog_dyn(&mut self, server: &ServerKey, dir: Option<&str>, same_peer: &SamePeer<'_>) {
        let mut cancel_fetch = false;
        for (k, entry) in &mut self.by_server {
            if !same_peer(k, server) { continue; }
            let was_reading = matches!(entry.catalog, search::Catalog::Reading { .. });
            search::step_catalog(&mut self.seq, &mut entry.catalog, search::CatalogEvent::Invalidated { directory: dir });
            if was_reading && matches!(entry.catalog, search::Catalog::Unread) && self.catalog_server.as_ref().is_some_and(|cur| same_peer(cur, k)) {
                cancel_fetch = true;
            }
        }
        if cancel_fetch || (dir.is_none() && self.catalog_server.as_ref().is_some_and(|cur| same_peer(cur, server))) {
            self.catalog_fetch.cancel();
            self.catalog_server = None;
        }
    }

    /// True when any cached catalog, projection cache entry, search, directory search, or in-flight
    /// catalog fetch belongs to `server` (or an equivalent peer per `same_peer`).
    #[inline] pub fn has_server(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.has_server_dyn(server, &same_peer) }
    #[inline(never)] fn has_server_dyn(&self, server: &ServerKey, same_peer: &SamePeer<'_>) -> bool {
        self.by_server.keys().any(|k| same_peer(k, server))
            || self.catalog_server.as_ref().is_some_and(|k| same_peer(k, server))
            || self.search_server.as_ref().is_some_and(|k| same_peer(k, server))
            || self.cache.try_borrow().is_ok_and(|c| c.has_server(server, same_peer))
            || self.directory.has_server(server, same_peer)
    }

    /// Drops all cached mention catalogs and session search matches for `server` (and any alias
    /// matching `same_peer`) when its connection is removed or replaced, cancelling its in-flight
    /// catalog fetch and closing active searches scoped to it.
    #[inline] pub fn forget_server(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) { self.forget_server_dyn(server, &same_peer) }
    #[inline(never)] fn forget_server_dyn(&mut self, server: &ServerKey, same_peer: &SamePeer<'_>) {
        let mut had_reading = false;
        self.by_server.retain(|k, e| {
            if same_peer(k, server) {
                had_reading |= matches!(e.catalog, search::Catalog::Reading { .. });
                false
            } else {
                true
            }
        });
        if self.by_server.is_empty() && self.by_server.capacity() > 0 {
            self.by_server.shrink_to_fit();
        }
        if had_reading || self.catalog_server.as_ref().is_some_and(|k| same_peer(k, server)) {
            self.catalog_fetch.cancel();
            self.catalog_server = None;
        }
        if self.search_server.as_ref().is_some_and(|k| same_peer(k, server)) {
            self.close_search();
        }
        self.directory.forget(server, same_peer);
        self.invalidate_cache();
    }

    /// Untracked pre-check whether maintenance pruning would drop stale server catalogs, excess
    /// `ServerMentions::found` entries, or oversized vector/map capacity.
    pub fn has_prunable(
        &self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_session: &dyn Fn(&str) -> bool,
    ) -> bool {
        let idle = self.is_idle();
        let closed_cap = if idle { MAINTENANCE_CLOSED_FOUND } else { MAX_FOUND_PER_SERVER };
        if (self.by_server.is_empty() && self.by_server.capacity() > 0)
            || self.by_server.capacity() > self.by_server.len().max(4).saturating_mul(2)
        {
            return true;
        }
        let search_open = !matches!(self.search, search::Search::Closed);
        let is_active_search = |srv: &ServerKey| search_open && self.search_server.as_ref() == Some(srv);
        for (srv, entry) in &self.by_server {
            if !keep_server(srv) && !is_active_search(srv) && self.catalog_server.as_ref() != Some(srv) {
                return true;
            }
            if !idle && is_active_search(srv) {
                continue;
            }
            if (entry.found.is_empty() && entry.found.capacity() > 0)
                || entry.found.capacity() > entry.found.len().max(16).saturating_mul(2)
                || entry.found.iter().filter(|s| !keep_session(&s.id)).count() > closed_cap
            {
                return true;
            }
        }
        false
    }

    /// Prunes dead servers and trims `ServerMentions::found` to kept sessions plus a bounded
    /// recency tail, shrinking oversized buffers and invalidating the projection cache on change.
    pub fn prune_maintenance(
        &mut self,
        keep_server: &dyn Fn(&ServerKey) -> bool,
        keep_session: &dyn Fn(&str) -> bool,
    ) -> bool {
        let idle = self.is_idle();
        let mut changed = false;
        let prev_servers = self.by_server.len();
        let active_search_srv = (!matches!(self.search, search::Search::Closed))
            .then(|| self.search_server.clone())
            .flatten();
        let active_catalog_srv = self.catalog_server.clone();
        self.by_server.retain(|srv, _| {
            keep_server(srv)
                || active_search_srv.as_ref() == Some(srv)
                || active_catalog_srv.as_ref() == Some(srv)
        });
        changed |= self.by_server.len() != prev_servers;
        if self.by_server.is_empty() && self.by_server.capacity() > 0 {
            self.by_server.shrink_to_fit();
        } else if self.by_server.capacity() > self.by_server.len().max(4).saturating_mul(2) {
            let len = self.by_server.len();
            self.by_server.shrink_to(len);
        }
        let closed_cap = if idle { MAINTENANCE_CLOSED_FOUND } else { MAX_FOUND_PER_SERVER };
        for (srv, entry) in &mut self.by_server {
            if !idle && active_search_srv.as_ref() == Some(srv) {
                continue;
            }
            let before = entry.found.len();
            let closed = entry.found.iter().filter(|s| !keep_session(&s.id)).count();
            if closed > closed_cap {
                let mut kept = Vec::with_capacity(before.saturating_sub(closed) + closed_cap);
                let mut extra = Vec::with_capacity(closed);
                for s in entry.found.drain(..) {
                    if keep_session(&s.id) { kept.push(s); } else { extra.push(s); }
                }
                extra.sort_by(|a, b| b.updated.cmp(&a.updated));
                extra.truncate(closed_cap);
                kept.extend(extra);
                entry.found = kept;
            }
            changed |= entry.found.len() != before;
            if (entry.found.is_empty() && entry.found.capacity() > 0)
                || entry.found.capacity() > entry.found.len().max(16).saturating_mul(2)
            {
                entry.found.shrink_to_fit();
            }
        }
        if changed {
            self.invalidate_cache();
        }
        changed
    }
}

#[inline(never)]
fn find_peer<'a>(by_server: &'a HashMap<ServerKey, ServerMentions>, server: &ServerKey, same_peer: &SamePeer<'_>, matches: &dyn Fn(&ServerMentions) -> bool) -> Option<&'a ServerMentions> {
    by_server.get(server).filter(|s| matches(s)).or_else(|| by_server.iter().find_map(|(k, e)| (k != server && same_peer(k, server) && matches(e)).then_some(e)))
}

/// Bounds `found` toward `max` entries, preserving 100% of `protect` entries (the active
/// search reply) and evicting historical non-matching entries oldest-`updated` first.
pub(crate) fn cap_found(found: &mut Vec<SessionInfo>, max: usize, protect: &dyn Fn(&str) -> bool) {
    if found.len() > max {
        let mut protected = Vec::new();
        let mut historical = Vec::new();
        for s in found.drain(..) {
            if protect(&s.id) {
                protected.push(s);
            } else {
                historical.push(s);
            }
        }
        let room = max.saturating_sub(protected.len());
        if historical.len() > room {
            historical.sort_by(|a, b| b.updated.cmp(&a.updated));
            historical.truncate(room);
        }
        protected.extend(historical);
        *found = protected;
    }
    if found.capacity() > found.len().max(max).saturating_mul(2) {
        found.shrink_to_fit();
    }
}

/// Display title for a session, falling back to the localized "Untitled session" label.
pub fn title_of(s: &SessionInfo) -> String {
    if s.title.is_empty() {
        opencode_i18n::t!("rune.session.untitled").into()
    } else {
        s.title.to_string()
    }
}

/// Fixture `/api/agent` subagents (live server reads stream via [`wire::parse_subagents_bytes`]):
/// Desktop offers agents that aren't hidden or primary.
fn subagents(v: &Value) -> Vec<(String, String)> {
    data_list(v)
        .filter(|a| a["hidden"].as_bool() != Some(true) && a["mode"].as_str() != Some("primary"))
        .filter_map(|a| Some((a["id"].as_str().or(a["name"].as_str())?.to_owned(), a["description"].as_str().unwrap_or("").to_owned())))
        .collect()
}

/// A found path as a row and its pill say it: the server's path as it comes, separators and all,
/// as Desktop's `path.normalize` keeps them (`workspaces/files/path.ts:91-121`), so a folder
/// on Windows reads `src/util\` there too; a `./` before it goes.
pub fn shown_path(path: &str) -> String {
    path.strip_prefix("./").or_else(|| path.strip_prefix(".\\")).unwrap_or(path).to_owned()
}

/// `/api/fs/find`'s paths.
pub fn found_paths(v: &Value) -> Vec<String> {
    data_list(v).filter_map(|f| f["path"].as_str().or(f.as_str()).map(str::to_owned)).collect()
}

/// Matches a nested `@alias/...` query against visible references, returning the longest matching
/// reference and the sub-query after `/`. Bare `@alias` (without `/`) returns `None` so it stays
/// a reference-folder mention.
pub(crate) fn nested_reference<'a>(query: &'a str, references: &'a [Reference]) -> Option<(&'a Reference, &'a str)> {
    if references.iter().any(|reference| reference.name == query) {
        return None;
    }
    references
        .iter()
        .filter_map(|reference| {
            let sub = query.strip_prefix(&reference.name)?.strip_prefix('/')?;
            Some((reference, sub))
        })
        .max_by_key(|(reference, _)| reference.name.len())
}

/// Resolves a path returned by `/api/fs/list` inside `reference.path` to `(absolute, label)`,
/// retaining `alias/` in the display label and rejecting paths that escape `reference.path`.
pub(crate) fn resolve_reference_path(reference: &Reference, raw: &str) -> Option<(String, String)> {
    let windows = opencode_kit::path::windows(&reference.path);
    let trimmed = if windows {
        raw.strip_prefix("./").or_else(|| raw.strip_prefix(".\\")).unwrap_or(raw)
    } else {
        raw.strip_prefix("./").unwrap_or(raw)
    };
    let is_abs = if windows {
        opencode_kit::path::is_absolute(trimmed)
    } else {
        trimmed.starts_with('/')
    };
    // `wire.rs` encodes via `opencode_kit::path::encode_path`, which splits on `\`; omit POSIX
    // roots and entries with literal backslashes rather than mis-targeting another path on send.
    if trimmed.is_empty()
        || trimmed == "."
        || is_abs
        || (!windows && (reference.path.contains('\\') || trimmed.contains('\\')))
    {
        return None;
    }
    let escaped = if windows {
        trimmed.split(['/', '\\']).any(|seg| seg == "..")
    } else {
        trimmed.split('/').any(|seg| seg == "..")
    };
    if escaped {
        return None;
    }
    let display_rel = if windows {
        trimmed.replace('\\', "/")
    } else {
        trimmed.to_owned()
    };
    let clean = display_rel.trim_start_matches('/');
    if clean.is_empty() {
        return None;
    }
    let absolute = if windows {
        let root = reference.path.trim_end_matches(['/', '\\']);
        let rel = trimmed.replace('/', "\\");
        format!("{root}\\{rel}")
    } else {
        let root = reference.path.trim_end_matches('/');
        if root.is_empty() { format!("/{trimmed}") } else { format!("{root}/{trimmed}") }
    };
    let label = format!("{}/{clean}", reference.name);
    Some((absolute, label))
}

/// `/api/reference`'s references that aren't hidden, described by their own words or their source.
fn references(v: &Value) -> Vec<Reference> {
    data_list(v)
        .filter(|r| r["hidden"].as_bool() != Some(true))
        .filter_map(|r| {
            let source = &r["source"];
            let from = if source["type"].as_str() == Some("git") { &source["repository"] } else { &source["path"] };
            Some(Reference {
                name: r["name"].as_str()?.to_owned(),
                path: r["path"].as_str()?.to_owned(),
                description: r["description"].as_str().or(from.as_str()).unwrap_or("").to_owned(),
            })
        })
        .collect()
}

fn skills(v: &Value) -> Vec<Skill> {
    data_list(v)
        .filter_map(|s| {
            let id = s["id"].as_str()?.to_owned();
            Some(Skill { name: s["name"].as_str().unwrap_or(&id).to_owned(), description: s["description"].as_str().unwrap_or("").to_owned(), id })
        })
        .collect()
}

/// The `@` before the caret and the query after it. Closed, the query is one run of non-space
/// characters; open, single spaces join words (and one may trail), so multi-word session titles
/// stay searchable. The `@` starts the text or follows whitespace.
pub fn trigger(before: &str, open: bool) -> Option<(usize, &str)> {
    let at = before.rfind('@')?;
    if before[..at].chars().next_back().is_some_and(|c| !c.is_whitespace()) {
        return None;
    }
    let query = &before[at + 1..];
    let ok = if open {
        !query.starts_with(' ') && !query.contains("  ") && query.chars().all(|c| c == ' ' || !c.is_whitespace())
    } else {
        !query.chars().any(char::is_whitespace)
    };
    ok.then_some((at, query))
}

// ---------------------------------------------------------------------------------------------
// Non-generic host entrypoints

/// Connects the window waker to all background fetchers and the fixture path index.
pub fn setup(host: &mut dyn MentionsHost, waker: Waker) {
    host.mentions_mut().set_waker(waker);
}

/// Whether there is a live server to search (fixtures search locally).
pub fn is_server(host: &dyn MentionsHost) -> bool {
    host.is_live()
}

/// Resolves a skill `name_or_id` to its canonical id for `(server, directory)` (or fixture skills
/// when `host` is not connected to a live server).
pub fn resolve_skill_id_for<'a>(host: &'a dyn MentionsHost, server: &ServerKey, directory: &str, name_or_id: &str) -> Option<&'a str> {
    let mentions = host.mentions();
    let list = if host.is_live() {
        mentions.skills_for_matching(server, directory, |a, b| host.same_peer_key(a, b))
    } else {
        mentions.fixture_skills(server)
    };
    list.iter().find(|sk| sk.id == name_or_id || sk.name == name_or_id).map(|sk| sk.id.as_str())
}

/// The open `@` list's query.
pub fn query(host: &dyn MentionsHost) -> Option<String> {
    host.mention_query().map(str::to_owned)
}

/// The highlighted row key in the open `@` list.
pub fn active(host: &dyn MentionsHost) -> Option<String> {
    host.mention_active().map(str::to_owned)
}

/// Opens the `@` mentions popover and syncs its searches.
pub fn open(host: &mut dyn MentionsHost, tx: &mut Tx) {
    host.open_mentions_popover(tx);
    sync_search(host, tx);
}

/// Closes active mention searches and dismisses the suggestion popover.
pub fn close(host: &mut dyn MentionsHost, tx: &mut Tx) {
    close_search(host);
    host.dismiss_suggestions(tx);
}

/// Closes active file and session searches without dismissing unrelated popovers.
pub fn close_search(host: &mut dyn MentionsHost) {
    if !matches!(host.mentions().search, search::Search::Closed) {
        host.mentions_mut().close_search();
    }
}

/// Routes a key event to the open `@` mentions popover; returns `false` when closed.
pub fn key(host: &mut dyn MentionsHost, ev: &KeyEvent, tx: &mut Tx) -> bool {
    if host.mention_query().is_none() {
        return false;
    }
    host.suggest_key(ev, tx)
}

/// The row's pill replaces the `@query` before the caret, with a space after it
/// (`addMention`): from the last `@` before the caret that isn't a pill's, or at the caret
/// when there's none.
pub fn pick(host: &mut dyn MentionsHost, key: &str) {
    let Some(item) = index::mention_items_shared(host)
        .iter()
        .find(|i| i.key == key)
        .cloned()
        .or_else(|| index::shown_mention(host, key))
    else {
        return;
    };
    let composer = host.composer_mut();
    let caret = composer.focus.min(composer.text.len());
    let pills: Vec<_> = composer.pills().map(|(r, _)| r).collect();
    let at = composer.text[..caret]
        .rmatch_indices('@')
        .map(|(i, _)| i)
        .find(|i| !pills.iter().any(|r| r.start <= *i && *i < r.end))
        .unwrap_or(caret);
    if item.kind == Kind::Attachment
        && let Some(att_id) = item.key.strip_prefix("attachment:")
    {
        insert_attachment_mention(composer, att_id, &item.label, Some(at..caret));
    } else if item.key.starts_with("plugin:") {
        composer.set_selection(at, caret);
        composer.insert(&item.content);
        composer.insert(" ");
    } else {
        composer.replace_with_pill(at..caret, item.key.clone(), &item.content);
        composer.insert(" ");
    }
    host.on_mention_inserted(&item);
}
