//! Comments on lines of a file, as Desktop's Files and Changes views write them
//! (`createLineCommentControllerV2`, `gui-plugins/src/file/view.tsx:327-418`,
//! `session-ui/src/v2/components/session-review-file-preview-v2.tsx:118-208`, and the narrow
//! review's `SessionReview`): lines selected in a file's code or diff open a comment box under
//! them; a comment goes to the composer as a card (`composer.attach`), shows under its lines in
//! every view of that file, and can be edited or deleted there. The prompt that sends it carries
//! it as a file of those lines and a line of its text (`opencode_kit::model::FileComment`), and
//! clears the session's comments (`submit.ts:413-417`).
//!
//! A session's comments (`comments.tsx`) and its comment focus hand-off (`focus`) are the app's;
//! each view keeps its own mode per file (`machine`).

mod cards;
mod editor;
pub mod focus;
pub mod host;
mod index;
pub mod machine;
mod peers;
pub mod saved;
#[cfg(target_arch = "wasm32")]
pub mod saved_bridge;
pub mod selection;
pub mod view;

use std::cell::Cell;
use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use opencode_ui::popup::Menu;
use rune::machine::{Attempt, Seq};
use rune::{El, TextEdit, Tx, WakeKey, Waker};
use rune_kit::diff::Side;
use serde_json::Value;

#[cfg(target_arch = "wasm32")]
pub use cards::expire_pending_focus;
pub use cards::{
    add_comment_with_id, clear_line_comments, focused_comment_id, focused_comment_id_matching,
    open_line_comment_card, remove_line_comment, remove_line_comment_card, set_focused_comment,
    update_comment_by_id,
};
pub use editor::{
    line_comment, line_comment_config, line_comment_field, modifiers, poll, restore_discarded_comment,
};
pub use machine::{Mode, Range};
pub use saved::poll as poll_saved;

use crate::quote::QuoteHost;

/// Unique even ASCII `WakeKey` (`b"lnc_foc0"`, LSB `0`) for pending line-comment focus timeouts.
const LINE_CMT_FOCUS_WAKE_KEY: WakeKey = WakeKey::new(0x6c6e_635f_666f_6330);

/// Callback invoked when a line-comment card's popup menu closes.
pub type CommentMenuPick = Rc<dyn Fn(&mut dyn LineCommentsHost, Option<&str>, &mut Tx)>;

/// Callback invoked once persisted comment rows have been read off the UI thread.
pub type SavedCommentsLoaded = Box<dyn FnOnce(Vec<(String, String)>) + Send>;

/// Plain-function-pointer coercion pair passed into `wasm32` UI entry points so a lazy UI chunk
/// can borrow `&dyn LineCommentsHost` / `&mut dyn LineCommentsHost` without emitting a second
/// `<H as LineCommentsHost>` vtable or hoisting it into `shared.wasm`.
#[cfg(target_arch = "wasm32")]
pub struct HostCast<H: 'static> {
    pub as_ref: for<'a> fn(&'a H) -> &'a (dyn LineCommentsHost + 'a),
    pub as_mut: for<'a> fn(&'a mut H) -> &'a mut (dyn LineCommentsHost + 'a),
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> Clone for HostCast<H> {
    fn clone(&self) -> Self { *self }
}

#[cfg(target_arch = "wasm32")]
impl<H: 'static> Copy for HostCast<H> {}

#[cfg(target_arch = "wasm32")]
impl<H: LineCommentsHost + 'static> HostCast<H> {
    pub fn of() -> Self {
        fn cast_ref<'a, T: LineCommentsHost + 'static>(s: &'a T) -> &'a (dyn LineCommentsHost + 'a) { s }
        fn cast_mut<'a, T: LineCommentsHost + 'static>(s: &'a mut T) -> &'a mut (dyn LineCommentsHost + 'a) { s }
        Self { as_ref: cast_ref::<H>, as_mut: cast_mut::<H> }
    }
}

/// Per-server map of per-session line comments (`LineComments::by_server`).
#[cfg(target_arch = "wasm32")]
pub type ServerCommentsMap = HashMap<ServerKey, HashMap<String, SessionComments>>;

/// Function pointer ensuring `(bucket, session)` exists in [`ServerCommentsMap`].
#[cfg(target_arch = "wasm32")]
pub type EnsureSessionFn = for<'a> fn(&'a mut ServerCommentsMap, ServerKey, String) -> &'a mut SessionComments;

/// Plain-function-pointer bridge installed by `annotations` (and eagerly before Frame 0 on
/// unsplit `wasm32`) so `editor::line_comment` in a lazy UI chunk can persist draft/edit/delete
/// transitions and ensure session buckets without pulling `cards` or `HashMap::entry`
/// monomorphizations into `shared.wasm`.
#[cfg(target_arch = "wasm32")]
#[derive(Clone, Copy)]
pub struct CardsHooks {
    pub add: fn(&mut dyn LineCommentsHost, &Spot, Range, String, bool, &mut Tx),
    pub update: fn(&mut dyn LineCommentsHost, &Spot, &str, Range, String, bool, &mut Tx),
    pub remove: fn(&mut dyn LineCommentsHost, &ServerKey, &str, &str),
    pub ensure_session: EnsureSessionFn,
}

#[cfg(target_arch = "wasm32")]
thread_local! {
    static CARDS_HOOKS: Cell<Option<CardsHooks>> = const { Cell::new(None) };
}

/// Installs the card-store hooks used by `editor::line_comment` on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn install_cards_hooks(hooks: CardsHooks) {
    CARDS_HOOKS.set(Some(hooks));
}

/// Builds and installs the default card-store hooks on `wasm32`.
#[cfg(target_arch = "wasm32")]
pub fn install_default_cards_hooks() {
    install_cards_hooks(cards::hooks());
}

#[cfg(target_arch = "wasm32")]
pub(super) fn cards_hooks() -> Option<CardsHooks> {
    CARDS_HOOKS.get()
}

/// Object-safe host boundary for code and diff line comments across Files, wide Review diffs,
/// and narrow Changes.
///
/// Extends [`QuoteHost`] because line comments share the composer's pending comment cards
/// ([`crate::quote::Quotes`]), composer focus, spellcheck setting, and `@` file path search.
pub trait LineCommentsHost: QuoteHost + opencode_kernel::AppEnv {
    /// Line-comments state (tracked read).
    fn line_comments(&self) -> &LineComments;
    /// Line-comments state without registering a reactive read (for poll/tick gates).
    fn line_comments_untracked(&self) -> &LineComments {
        self.line_comments()
    }
    /// Line-comments state (tracked write — callers only invoke when mutating).
    fn line_comments_mut(&mut self) -> &mut LineComments;

    /// Active server key currently checked out by the host.
    fn active_server(&self) -> ServerKey {
        ServerKey::sidecar()
    }

    /// Whether two server keys refer to the same live server peer.
    fn same_peer_key(&self, a: &ServerKey, b: &ServerKey) -> bool {
        a == b
    }

    /// Returns the canonical storage key for `key` (e.g. mapping `wasm32` sidecar aliases).
    fn normalize_peer_key(&self, key: &ServerKey) -> ServerKey {
        key.clone()
    }

    /// Resolves the owning server for a legacy unscoped `comments:<session_id>` row, or `None`
    /// when ownership is unknown or ambiguous across distinct non-aliased server tabs or windows.
    fn legacy_comment_server(&self, session: &str) -> Option<ServerKey> {
        let _ = session;
        None
    }

    /// Whether `spot` belongs to the currently active server.
    fn spot_on_active_server(&self, spot: &Spot) -> bool {
        self.same_peer_key(&spot.server, &self.active_server())
    }

    /// Whether the shared viewer for `spot` currently holds a selection on a different file, so
    /// passive resync avoids clobbering it.
    fn view_selection_on_other_file(&self, spot: &Spot) -> bool {
        let _ = spot;
        false
    }

    /// The lines currently highlighted in the code or diff viewer at `spot`.
    fn view_selection(&self, spot: &Spot) -> Option<Range> {
        let _ = spot;
        None
    }

    /// Updates the highlighted lines in the code or diff viewer at `spot`.
    fn set_view_selection(&mut self, spot: &Spot, range: Option<Range>) {
        let _ = (spot, range);
    }
    /// 64-bit stamp of host inputs read by passive selection resync; `0` disables caching.
    fn selection_resync_stamp(&self) -> u64 { 0 }

    /// Reads up to two preview lines (`previewSelectedLines`) from the code or diff viewer at `spot`.
    fn line_preview(&self, spot: &Spot, range: Range) -> Option<String> {
        let _ = (spot, range);
        None
    }

    /// Which comment surface of `(server, sid)` is currently displaying `path`, if any.
    fn showing_surface(&self, server: &ServerKey, sid: &str, path: &str) -> Option<Surface> {
        let _ = (server, sid, path);
        None
    }

    /// Scrolls the viewer at `spot` so `range` is visible.
    fn scroll_to_lines(&mut self, spot: &Spot, range: Range, tx: &mut Tx) {
        let _ = (spot, range, tx);
    }

    /// Opens the surface (`CommentOrigin::Review` -> Changes preview, otherwise Files tab) for
    /// `path` in `(server, sid)` when a composer file-comment card is clicked.
    fn open_comment_source(&mut self, server: &ServerKey, sid: &str, path: &str, origin: Option<CommentOrigin>, tx: &mut Tx) {
        let _ = (server, sid, path, origin, tx);
    }

    /// Offers an undo toast when a comment box closes with non-trivial typed words (`Discarded`).
    fn offer_discarded_comment(&mut self, title: &'static str, discarded: Discarded) {
        let _ = (title, discarded);
    }

    /// Wraps a comment card's `...` trigger button (`trigger`) as a popup menu trigger anchored at
    /// `anchor` that opens `menu` and forwards the picked item id (`Some("edit")`,
    /// `Some("delete")`, or `None`) to `on_pick`.
    ///
    /// Hosts implementing [`opencode_ui::popup::PopupHost`] can delegate in one line to
    /// [`view::popup_menu_button`].
    fn wrap_comment_menu_button(
        &self,
        trigger: El,
        anchor: String,
        menu: Menu,
        on_pick: CommentMenuPick,
    ) -> El {
        drop((anchor, menu, on_pick));
        trigger
    }

    /// Whether persistent storage is initialized and ready for loading/saving comments.
    fn storage_ready(&self) -> bool {
        false
    }

    /// Loads all persisted `(key, json_value)` rows in `namespace` (`saved::NAMESPACE`) off the
    /// UI thread and invokes `on_loaded` once ready.
    fn load_saved_comments(&self, namespace: &'static str, on_loaded: SavedCommentsLoaded) {
        drop((namespace, on_loaded));
    }

    /// Persists a session's encoded comments JSON under `(namespace, key)`.
    fn save_comments_json(&self, namespace: &'static str, key: &str, value: &Value) {
        let _ = (namespace, key, value);
    }

    /// Deletes persisted comments under `(namespace, key)` when a session's comment list empties.
    fn delete_saved_comments(&self, namespace: &'static str, key: &str) {
        let _ = (namespace, key);
    }
}

/// A saved comment on lines of a file (`LineComment`, `composer/schema.ts`).
#[derive(Clone, Debug, PartialEq)]
pub struct LineComment {
    pub id: String,
    pub file: String,
    pub selection: Range,
    pub comment: String,
    /// When it was written, in ms since the epoch.
    pub time: i64,
}

/// The view a mode belongs to: the Files tab, the wide Changes preview, or the narrow Changes
/// list (whose files share one set of modes, `transitionReviewCommentModes`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Surface {
    Files,
    Review,
    Narrow,
}

impl Surface {
    pub fn origin(self) -> CommentOrigin {
        if self == Surface::Files { CommentOrigin::File } else { CommentOrigin::Review }
    }
}

/// Where a comment box stands: a session's file in a view.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct Spot {
    pub server: ServerKey,
    pub session: String,
    pub surface: Surface,
    pub path: String,
}

impl Spot {
    /// Element key for this spot's open line-comment text field, unique across multi-file views.
    pub fn field_key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (&self.server, self.surface as u8, &self.path).hash(&mut h);
        format!("line-comment-field-{:016x}", h.finish())
    }
}

/// One session's comments (`createCommentSessionState`).
#[derive(Default)]
pub struct SessionComments {
    /// In the order they were written (`time`).
    list: Vec<LineComment>,
    /// Lazy `file -> ascending indices in list`, kept in sync across all mutations of `list`.
    by_file: index::FileIndex,
    pub focus: focus::Focus,
    modes: HashMap<Surface, HashMap<String, Mode>>,
}

impl SessionComments {
    pub fn list(&self) -> &[LineComment] {
        &self.list
    }

    pub fn replace_list(&mut self, list: Vec<LineComment>) {
        self.by_file.clear();
        self.list = list;
    }

    pub(super) fn push(&mut self, comment: LineComment) {
        let idx = self.list.len();
        self.by_file.push(&comment.file, idx);
        self.list.push(comment);
    }

    pub(super) fn remove_by_id(&mut self, id: &str) -> Option<LineComment> {
        let idx = self.list.iter().position(|c| c.id == id)?;
        self.by_file.clear();
        Some(self.list.remove(idx))
    }

    pub(super) fn clear_list(&mut self) {
        self.by_file.clear();
        self.list.clear();
    }

    pub(super) fn mutate_list(&mut self, f: impl FnOnce(&mut Vec<LineComment>)) {
        self.by_file.clear();
        f(&mut self.list);
    }

    fn has_transient(&self) -> bool {
        !self.modes.is_empty() || self.by_file.is_built()
    }

    fn clear_transient(&mut self, focus_seq: &mut Seq) -> bool {
        let mut cleared = false;
        if !self.modes.is_empty() {
            self.modes.clear();
            self.modes.shrink_to_fit();
            drop(focus::step(focus_seq, &mut self.focus, focus::Event::Reset));
            cleared = true;
        }
        cleared |= self.by_file.clear();
        cleared
    }

    pub fn mode(&self, surface: Surface, path: &str) -> &Mode {
        static IDLE: Mode = Mode::Idle;
        self.modes.get(&surface).and_then(|m| m.get(path)).unwrap_or(&IDLE)
    }

    pub fn on_file<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a LineComment> + 'a {
        self.by_file.on_file(&self.list, path)
    }
}

/// Every session's line comments.
#[derive(Default)]
pub struct LineComments {
    pub selection: selection::State,
    /// Server-scoped comment state so identical session IDs never collide across servers.
    pub by_server: HashMap<ServerKey, HashMap<String, SessionComments>>,
    next: u64,
    focus_seq: Seq,
    focus_wake: Cell<Option<f64>>,
    field_seq: Seq,
    mode_rev: u64,
    poll: host::PollCache,
    /// The open editor's `@` search, and the editor it's for.
    pub(crate) mention_fetch: opencode_kit::async_task::AsyncLatest<(Attempt, Option<Vec<String>>)>,
    mention_for: Option<Spot>,
    /// Takes an edit that lands after its editor closed.
    pub(crate) spare: TextEdit,
    /// The composer card the user opened last (`activeContextID`) and its owning server, lit until
    /// clicked again.
    pub active_card: Option<(ServerKey, u64)>,
    /// A box opened or closed at this spot under a pointer that hasn't moved since: the gutter's
    /// `+` hides until it does (`LineNotes::plus_quiet`).
    pub plus_quiet: Option<Spot>,
    /// What the database keeps of every session's list (`saved`).
    pub(crate) saved: saved::Saved,
    /// Whether the lazy line-comment UI chunk is ready on `wasm32` (hashed into non-empty
    /// version stamps so cached code/diff views re-render once comment cards become available).
    #[cfg(target_arch = "wasm32")]
    pub(crate) ui_ready: bool,
}

impl LineComments {
    /// Approximate heap bytes retained across all sessions' line comments, open drafts,
    /// selection toolbar offers, and persistence queues.
    pub fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let spot_b = |s: &Spot| {
            s.server
                .as_str()
                .len()
                .saturating_add(s.session.capacity())
                .saturating_add(s.path.capacity())
        };
        let mention_b = |m: &crate::quote::comment::Mention| match m {
            crate::quote::comment::Mention::Idle => 0,
            crate::quote::comment::Mention::Dismissed { query, .. } => query.capacity(),
            crate::quote::comment::Mention::Loading { token, items, .. }
            | crate::quote::comment::Mention::Open { token, items, .. } => token
                .query
                .capacity()
                .saturating_add(items.capacity().saturating_mul(size_of::<String>()))
                .saturating_add(items.iter().fold(0usize, |a, s| a.saturating_add(s.capacity()))),
        };
        let draft_b = |d: &machine::Draft| {
            d.text
                .text
                .capacity()
                .saturating_add(d.original.capacity())
                .saturating_add(mention_b(&d.field.mention))
        };
        let mut total = self
            .by_server
            .capacity()
            .saturating_mul(size_of::<(ServerKey, HashMap<String, SessionComments>)>() + 1)
            .saturating_add(self.spare.text.capacity())
            .saturating_add(self.mention_for.as_ref().map_or(0, spot_b))
            .saturating_add(self.active_card.as_ref().map_or(0, |(srv, _)| srv.as_str().len()))
            .saturating_add(self.plus_quiet.as_ref().map_or(0, spot_b))
            .saturating_add(self.saved.estimated_bytes());
        match &self.selection {
            selection::State::Settling { offer, .. } | selection::State::Shown(offer) => {
                total = total
                    .saturating_add(offer.viewer.capacity())
                    .saturating_add(spot_b(&offer.spot));
            }
            selection::State::Idle | selection::State::Pressing => {}
        }
        for (srv, sessions) in &self.by_server {
            total = total
                .saturating_add(srv.as_str().len())
                .saturating_add(sessions.capacity().saturating_mul(size_of::<(String, SessionComments)>() + 1));
            for (sid, sess) in sessions {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(sess.list.capacity().saturating_mul(size_of::<LineComment>()))
                .saturating_add(sess.by_file.estimated_bytes())
                .saturating_add(sess.modes.capacity().saturating_mul(
                    size_of::<(Surface, HashMap<String, Mode>)>() + 1,
                ));
            for c in &sess.list {
                total = total
                    .saturating_add(c.id.capacity())
                    .saturating_add(c.file.capacity())
                    .saturating_add(c.comment.capacity());
            }
            match &sess.focus {
                focus::Focus::Idle => {}
                focus::Focus::Active(t) => {
                    total = total
                        .saturating_add(t.file.capacity())
                        .saturating_add(t.id.capacity());
                }
                focus::Focus::Pending { target, active, .. } => {
                    total = total
                        .saturating_add(target.file.capacity())
                        .saturating_add(target.id.capacity())
                        .saturating_add(active.as_ref().map_or(0, |a| {
                            a.file.capacity().saturating_add(a.id.capacity())
                        }));
                }
            }
            for by_path in sess.modes.values() {
                total = total.saturating_add(
                    by_path
                        .capacity()
                        .saturating_mul(size_of::<(String, Mode)>() + 1),
                );
                for (path, mode) in by_path {
                    total = total.saturating_add(path.capacity());
                    match mode {
                        Mode::Idle | Mode::Selecting { .. } => {}
                        Mode::Viewing { id, .. } => {
                            total = total.saturating_add(id.capacity());
                        }
                        Mode::Drafting { draft, .. } => {
                            total = total.saturating_add(draft_b(draft));
                        }
                        Mode::Editing { id, draft, .. } => {
                            total = total
                                .saturating_add(id.capacity())
                                .saturating_add(draft_b(draft));
                        }
                    }
                }
            }
            }
        }
        total
    }

    /// Connects the window waker to the line-comment editor's `@` file search.
    pub fn set_waker(&mut self, waker: Waker) {
        self.mention_fetch.set_waker(waker);
    }

    /// Marks the lazy line-comment UI chunk as ready on `wasm32`.
    #[cfg(target_arch = "wasm32")]
    pub fn set_ui_ready(&mut self) {
        self.ui_ready = true;
    }

    /// Whether any session has dirty line-comment changes awaiting persistence.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn saved_has_dirty(&self) -> bool { self.saved.has_dirty() }

    /// Whether an initial persisted-comments read is currently in flight.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn saved_is_reading(&self) -> bool { self.saved.is_reading() }

    /// Whether any pre-read deletion, clear, or forgotten-server tombstones are pending.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn saved_has_tombstones(&self) -> bool { self.saved.has_tombstones() }

    /// Monotonic counter incremented on every `wasm32` dirty touch or pre-read tombstone write.
    #[cfg(target_arch = "wasm32")]
    #[inline]
    pub fn saved_mutation_seq(&self) -> u64 { self.saved.mutation_seq() }

    /// Earliest finite pending focus-timeout deadline across all sessions, if any.
    fn earliest_focus_due(&self) -> Option<f64> {
        self.by_server
            .values()
            .flat_map(HashMap::values)
            .filter_map(|s| s.focus.deadline().map(|(_, due)| due).filter(|due| due.is_finite()))
            .min_by(f64::total_cmp)
    }

    /// Cancels `LINE_CMT_FOCUS_WAKE_KEY` when previously armed, without bumping tracking (`Cell`).
    pub(super) fn cancel_focus_wake(&self, tx: &mut Tx) {
        if self.focus_wake.take().is_some() {
            tx.cancel_wake(LINE_CMT_FOCUS_WAKE_KEY);
        }
    }

    /// Arms, updates, or cancels `LINE_CMT_FOCUS_WAKE_KEY` for this window's earliest pending
    /// focus timer without bumping reactive tracking (`Cell`).
    pub(super) fn sync_focus_wake(&self, tx: &mut Tx) {
        if let Some(due) = self.earliest_focus_due() {
            let now = tx.clock();
            if self.focus_wake.get().is_some_and(|prev| prev > now && prev.to_bits() == due.to_bits()) {
                return;
            }
            self.focus_wake.set(Some(due));
            tx.wake_at_key(LINE_CMT_FOCUS_WAKE_KEY, due);
        } else {
            self.cancel_focus_wake(tx);
        }
    }

    /// Looks up `(server, sid)` with an O(1) exact probe, falling back to an alias scan via `same_peer`.
    #[inline] pub fn session_matching(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Option<&SessionComments> { self.session_matching_dyn(server, sid, &same_peer) }

    pub fn session(&self, server: &ServerKey, sid: &str) -> Option<&SessionComments> { self.session_matching_dyn(server, sid, &peers::exact_peer) }

    /// Mutable lookup for `(server, sid)`, matching equivalent peer keys via `same_peer`.
    #[inline] pub fn session_mut_matching(&mut self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Option<&mut SessionComments> { self.session_mut_matching_dyn(server, sid, &same_peer) }

    #[inline] pub(crate) fn find_session_bucket(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Option<ServerKey> { self.find_session_bucket_dyn(server, sid, &same_peer) }

    /// Reuses an existing exact or aliased bucket key matching `server`, else returns `normalize(server)`.
    #[inline]
    pub fn resolve_server_key(
        &self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool, normalize: impl FnOnce(&ServerKey) -> ServerKey,
    ) -> ServerKey {
        self.find_server_key_dyn(server, &same_peer).unwrap_or_else(|| normalize(server))
    }

    /// Whether any inline line-comment editor in `(server, sid)` currently holds text focus.
    pub fn any_draft_focused(&self, server: &ServerKey, sid: &str) -> bool { self.any_draft_focused_matching_dyn(server, sid, &peers::exact_peer) }
    #[inline] pub fn any_draft_focused_matching(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.any_draft_focused_matching_dyn(server, sid, &same_peer) }

    /// What `(server, sid)`'s comments and every view's boxes show, for the narrow Changes list.
    pub fn version(&self, server: &ServerKey, sid: &str) -> u64 { self.version_matching_dyn(server, sid, &peers::exact_peer) }
    #[inline] pub fn version_matching(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> u64 { self.version_matching_dyn(server, sid, &same_peer) }

    /// Whether `plus_quiet` currently hides `+` buttons for `(server, sid, surface)`.
    pub fn plus_quiet_for(&self, server: &ServerKey, sid: &str, surface: Surface) -> bool { self.plus_quiet_for_matching_dyn(server, sid, surface, &peers::exact_peer) }
    #[inline] pub fn plus_quiet_for_matching(&self, server: &ServerKey, sid: &str, surface: Surface, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.plus_quiet_for_matching_dyn(server, sid, surface, &same_peer) }

    /// Whether `plus_quiet` currently hides `+` buttons for `(server, sid, surface, path)`.
    pub fn plus_quiet_on(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str) -> bool { self.plus_quiet_on_matching_dyn(server, sid, surface, path, &peers::exact_peer) }
    #[inline] pub fn plus_quiet_on_matching(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.plus_quiet_on_matching_dyn(server, sid, surface, path, &same_peer) }

    /// What `(server, sid)`'s comments and `surface`'s inline boxes show (`Dep::DiffView`, `Dep::NarrowReview`).
    pub fn surface_version(&self, server: &ServerKey, sid: &str, surface: Surface) -> u64 { self.surface_version_matching_dyn(server, sid, surface, &peers::exact_peer) }
    #[inline] pub fn surface_version_matching(&self, server: &ServerKey, sid: &str, surface: Surface, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> u64 { self.surface_version_matching_dyn(server, sid, surface, &same_peer) }

    /// What `(server, sid)`'s comments and inline box on `path` in `surface` show (`Dep::FilesDoc`, narrow `Dep::Files`).
    pub fn file_version(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str) -> u64 { self.file_version_matching_dyn(server, sid, surface, path, &peers::exact_peer) }
    #[inline] pub fn file_version_matching(&self, server: &ServerKey, sid: &str, surface: Surface, path: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> u64 { self.file_version_matching_dyn(server, sid, surface, path, &same_peer) }

    pub fn mode(&self, spot: &Spot) -> &Mode { self.mode_matching_dyn(spot, &peers::exact_peer) }
    #[inline] pub fn mode_matching(&self, spot: &Spot, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> &Mode { self.mode_matching_dyn(spot, &same_peer) }

    fn mode_mut(&mut self, spot: &Spot) -> Option<&mut Mode> {
        self.by_server.get_mut(&spot.server)?.get_mut(&spot.session)?.modes.get_mut(&spot.surface)?.get_mut(&spot.path)
    }

    /// The editor open at `spot`.
    pub fn draft_mut(&mut self, spot: &Spot) -> Option<&mut machine::Draft> { self.poll.invalidate_mention(); self.mode_mut(spot).and_then(Mode::draft_mut) }

    /// The text field of the editor open at `spot`, or the spare one.
    pub fn draft_text_mut(&mut self, spot: &Spot) -> &mut TextEdit {
        self.by_server
            .get_mut(&spot.server)
            .and_then(|m| m.get_mut(&spot.session))
            .and_then(|s| s.modes.get_mut(&spot.surface))
            .and_then(|m| m.get_mut(&spot.path))
            .and_then(Mode::draft_mut)
            .map_or(&mut self.spare, |d| &mut d.text)
    }

    /// Whether `self` retains prunable state for `(server, sid)` (empty bucket/entry, transient
    /// modes, or cached file index).
    #[inline] pub fn has_prunable_session(&self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.has_prunable_session_dyn(server, sid, &same_peer) }

    /// Whether `self` retains prunable per-session line-comment state for any pair rejected by `keep`.
    #[inline] pub fn has_prunable_sessions(&self, keep: impl Fn(&ServerKey, &str) -> bool) -> bool { self.has_prunable_sessions_dyn(&keep) }

    /// Releases transient UI modes and the cached file index (and removes empty entries) for closed
    /// `(server, sid)`, keeping persisted `list` rows intact so reopening the session restores its
    /// saved comments.
    #[inline] pub fn forget_session(&mut self, server: &ServerKey, sid: &str, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.forget_session_dyn(server, sid, &same_peer) }

    /// Prunes closed sessions' transient modes, cached file indices, and empty entries across
    /// `self.by_server`.
    #[inline] pub fn retain_sessions(&mut self, keep: impl Fn(&ServerKey, &str) -> bool) -> bool { self.retain_sessions_dyn(&keep) }

    #[inline] pub fn has_server_mention(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.has_server_mention_dyn(server, &same_peer) }

    #[inline] pub fn cancel_server_mention(&mut self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) { self.cancel_server_mention_dyn(server, &same_peer) }

    /// Returns the active composer card key when owned by `server` (or an equivalent peer).
    #[inline] pub fn active_card_for(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> Option<u64> { self.active_card_for_dyn(server, &same_peer) }

    /// Whether an active composer card is currently lit for `server` (or an equivalent peer).
    #[inline] pub fn has_active_card_for(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.active_card_for_dyn(server, &same_peer).is_some() }

    #[inline] pub fn has_server_selection(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool) -> bool { self.has_server_selection_dyn(server, &same_peer) }

    /// Untracked pre-check whether permanently forgetting `server` needs to mutate `self`.
    #[inline] pub fn has_server_state(&self, server: &ServerKey, same_peer: impl Fn(&ServerKey, &ServerKey) -> bool, record_forgotten: bool) -> bool { self.has_server_state_dyn(server, &same_peer, record_forgotten) }

    /// Drops all buckets matching `server` on permanent removal, queueing removed non-empty/dirty
    /// rows for deletion and guarding against an in-flight boot read when `record_forgotten`.
    #[inline]
    pub fn forget_server(
        &mut self,
        server: &ServerKey,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
        normalize: impl Fn(&ServerKey) -> ServerKey,
        record_forgotten: bool,
    ) {
        self.forget_server_dyn(server, &same_peer, &normalize, record_forgotten);
    }

    /// Records that `(server, sid)` was cleared before the initial saved-comment read landed so
    /// loaded rows are dropped and deleted instead of resurrected.
    #[inline]
    pub fn record_cleared_session(
        &mut self,
        server: &ServerKey,
        sid: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        self.saved.record_cleared_session(server, sid, same_peer);
    }

    /// Records that comment `id` on `(server, sid)` was deleted before the initial saved-comment
    /// read landed so it is filtered out when storage finishes loading.
    #[inline]
    pub fn record_deleted_comment(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        self.saved.record_deleted_comment(server, sid, id, same_peer);
    }

    /// Removes a pending pre-read deletion tombstone when a comment with `id` is added again.
    #[inline]
    pub fn unrecord_deleted_comment(
        &mut self,
        server: &ServerKey,
        sid: &str,
        id: &str,
        same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
    ) {
        self.saved.unrecord_deleted_comment(server, sid, id, same_peer);
    }

    /// Whether any pre-read deletion tombstones are recorded while awaiting the initial read.
    #[inline]
    pub fn has_deleted_comment_tombstones(&self) -> bool {
        self.saved.has_deleted_ids()
    }
}

fn shrink_map<K: Eq + std::hash::Hash, V>(map: &mut HashMap<K, V>, floor: usize) {
    if map.is_empty() {
        if map.capacity() > 0 { map.shrink_to_fit(); }
    } else if map.capacity() > map.len().max(floor).saturating_mul(2) {
        let len = map.len();
        map.shrink_to(len);
    }
}

pub(crate) fn resolve_bucket(host: &dyn LineCommentsHost, server: &ServerKey) -> ServerKey {
    host.line_comments_untracked().resolve_server_key(server, |a, b| host.same_peer_key(a, b), |k| host.normalize_peer_key(k))
}

pub(crate) fn session_bucket(host: &dyn LineCommentsHost, server: &ServerKey, sid: &str) -> Option<ServerKey> {
    host.line_comments_untracked().find_session_bucket(server, sid, |a, b| host.same_peer_key(a, b))
}

/// A comment box closed with words in it (Cancel, Escape), kept for as long as its undo toast.
#[derive(Clone, Debug)]
pub struct Discarded {
    spot: Spot,
    selection: Range,
    comment: String,
    /// The comment it was editing; none for a new one.
    edit: Option<String>,
}

impl Discarded {
    /// The server owning the discarded comment editor's spot.
    pub fn server(&self) -> &ServerKey { &self.spot.server }
}

/// Connects the window waker to the line-comment editor's `@` mention search.
pub fn setup(host: &mut dyn LineCommentsHost, waker: Waker) {
    host.line_comments_mut().set_waker(waker);
}

/// A view's lines: the mode holds the view's selection (`sync-selected`). The lines a view
/// already shows stay as they are, so a gesture still under way goes on.
pub(crate) fn sync_view_selection(host: &mut dyn LineCommentsHost, spot: &Spot, range: Option<Range>) {
    if host.view_selection(spot) == range {
        return;
    }
    host.set_view_selection(spot, range);
}

/// A comment's lines as a diff's selection of file `file`.
pub fn diff_selection(file: usize, r: Range) -> rune_kit::diff::LineRange {
    use rune_kit::diff::{LineRange, LineRef};
    let side = r.side.unwrap_or(Side::New);
    LineRange { file, start: LineRef::new(side, r.start), end: LineRef::new(r.end_side.unwrap_or(side), r.end) }
}
