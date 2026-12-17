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
pub mod machine;
pub mod saved;
pub mod selection;
pub mod view;

use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::CommentOrigin;
use opencode_ui::popup::Menu;
use rune::machine::{Attempt, Seq};
use rune::{El, TextEdit, Tx, Waker};
use rune_kit::diff::Side;
use serde_json::Value;

pub use cards::{
    add_comment_with_id, clear_line_comments, focused_comment_id, open_line_comment_card,
    remove_line_comment, remove_line_comment_card, set_focused_comment, update_comment_by_id,
};
pub use editor::{
    line_comment, line_comment_config, line_comment_field, modifiers, poll, restore_discarded_comment,
};
pub use machine::{Mode, Range};
pub use saved::poll as poll_saved;

use crate::quote::QuoteHost;

/// Callback invoked when a line-comment card's popup menu closes.
pub type CommentMenuPick = Rc<dyn Fn(&mut dyn LineCommentsHost, Option<&str>, &mut Tx)>;

/// Callback invoked once persisted comment rows have been read off the UI thread.
pub type SavedCommentsLoaded = Box<dyn FnOnce(Vec<(String, String)>) + Send>;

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

    /// Active server key for stamping newly constructed [`Spot`] values (empty when unscoped).
    fn comment_server(&self) -> String {
        String::new()
    }

    /// Whether two serialized comment server keys refer to the same server peer.
    fn same_comment_server(&self, a: &str, b: &str) -> bool {
        a == b
    }

    /// Whether `spot` belongs to the currently active server (unscoped spots match).
    fn spot_on_active_server(&self, spot: &Spot) -> bool {
        spot.server.is_empty() || self.same_comment_server(&spot.server, &self.comment_server())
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

    /// Reads up to two preview lines (`previewSelectedLines`) from the code or diff viewer at `spot`.
    fn line_preview(&self, spot: &Spot, range: Range) -> Option<String> {
        let _ = (spot, range);
        None
    }

    /// Which comment surface of session `sid` is currently displaying `path`, if any.
    fn showing_surface(&self, sid: &str, path: &str) -> Option<Surface> {
        let _ = (sid, path);
        None
    }

    /// Scrolls the viewer at `spot` so `range` is visible.
    fn scroll_to_lines(&mut self, spot: &Spot, range: Range, tx: &mut Tx) {
        let _ = (spot, range, tx);
    }

    /// Opens the surface (`CommentOrigin::Review` -> Changes preview, otherwise Files tab) for
    /// `path` in session `sid` when a composer file-comment card is clicked.
    fn open_comment_source(&mut self, sid: &str, path: &str, origin: Option<CommentOrigin>, tx: &mut Tx) {
        let _ = (sid, path, origin, tx);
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
    pub server: String,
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
    pub list: Vec<LineComment>,
    pub focus: focus::Focus,
    modes: HashMap<Surface, HashMap<String, Mode>>,
}

impl SessionComments {
    pub fn mode(&self, surface: Surface, path: &str) -> &Mode {
        static IDLE: Mode = Mode::Idle;
        self.modes.get(&surface).and_then(|m| m.get(path)).unwrap_or(&IDLE)
    }

    pub fn on_file<'a>(&'a self, path: &'a str) -> impl Iterator<Item = &'a LineComment> + 'a {
        self.list.iter().filter(move |c| c.file == path)
    }
}

/// Every session's line comments.
#[derive(Default)]
pub struct LineComments {
    pub selection: selection::State,
    pub sessions: HashMap<String, SessionComments>,
    next: u64,
    focus_seq: Seq,
    field_seq: Seq,
    /// The open editor's `@` search, and the editor it's for.
    pub(crate) mention_fetch: rune::Latest<(Attempt, Option<Vec<String>>)>,
    mention_for: Option<Spot>,
    /// Takes an edit that lands after its editor closed.
    pub(crate) spare: TextEdit,
    /// The composer card the user opened last (`activeContextID`), lit until clicked again.
    pub active_card: Option<u64>,
    /// A box opened or closed at this spot under a pointer that hasn't moved since: the gutter's
    /// `+` hides until it does (`LineNotes::plus_quiet`).
    pub plus_quiet: Option<Spot>,
    /// What the database keeps of every session's list (`saved`).
    pub(crate) saved: saved::Saved,
}

impl LineComments {
    /// Approximate heap bytes retained across all sessions' line comments, open drafts,
    /// selection toolbar offers, and persistence queues.
    pub fn estimated_bytes(&self) -> usize {
        use std::mem::size_of;
        let spot_b = |s: &Spot| {
            s.server
                .capacity()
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
            .sessions
            .capacity()
            .saturating_mul(size_of::<(String, SessionComments)>() + 1)
            .saturating_add(self.spare.text.capacity())
            .saturating_add(self.mention_for.as_ref().map_or(0, spot_b))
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
        for (sid, sess) in &self.sessions {
            total = total
                .saturating_add(sid.capacity())
                .saturating_add(sess.list.capacity().saturating_mul(size_of::<LineComment>()))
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
        total
    }

    /// Connects the window waker to the line-comment editor's `@` file search.
    pub fn set_waker(&mut self, waker: Waker) {
        self.mention_fetch.set_waker(waker);
    }

    pub fn session(&self, sid: &str) -> Option<&SessionComments> {
        self.sessions.get(sid)
    }

    /// Whether any inline line-comment editor in session `sid` currently holds text focus.
    pub fn any_draft_focused(&self, sid: &str) -> bool {
        self.sessions.get(sid).is_some_and(|s| {
            s.modes.values().flat_map(|m| m.values()).any(|mode| mode.draft().is_some_and(|d| d.text.focused))
        })
    }

    /// What session `sid`'s comments and every view's boxes show, for a view whose rows are
    /// built ahead of their layout (the narrow Changes list).
    pub fn version(&self, sid: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        if let Some(s) = self.sessions.get(sid) {
            for c in &s.list {
                (&c.id, &c.file, c.selection, &c.comment).hash(&mut h);
            }
            let mut modes: Vec<_> = s.modes.iter().flat_map(|(surface, m)| m.iter().map(move |(p, mode)| (*surface as u8, p, mode))).collect();
            // `(surface, path)` pairs are unique (outer key, inner key), so the unstable sort is deterministic.
            modes.sort_unstable_by(|a, b| (a.0, a.1).cmp(&(b.0, b.1)));
            for (surface, path, mode) in modes {
                (surface, path).hash(&mut h);
                host::hash_mode(mode, &mut h);
            }
        }
        h.finish()
    }

    /// Whether `plus_quiet` currently hides `+` buttons for `(sid, surface)`.
    pub fn plus_quiet_for(&self, sid: &str, surface: Surface) -> bool {
        self.plus_quiet.as_ref().is_some_and(|q| q.session == sid && q.surface == surface)
    }

    /// Whether `plus_quiet` currently hides `+` buttons for `(sid, surface, path)`.
    pub fn plus_quiet_on(&self, sid: &str, surface: Surface, path: &str) -> bool {
        self.plus_quiet
            .as_ref()
            .is_some_and(|q| q.session == sid && q.surface == surface && q.path == path)
    }

    /// What session `sid`'s comments and `surface`'s inline boxes show, for multi-file memoized
    /// surfaces (`Dep::DiffView`, `Dep::NarrowReview`).
    pub fn surface_version(&self, sid: &str, surface: Surface) -> u64 {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        self.plus_quiet_for(sid, surface).hash(&mut h);
        if let Some(s) = self.sessions.get(sid) {
            s.list.len().hash(&mut h);
            for c in &s.list {
                (&c.id, &c.file, c.selection, &c.comment).hash(&mut h);
            }
            if let Some(m) = s.modes.get(&surface) {
                m.len().hash(&mut h);
                match m.len() {
                    0 => {}
                    1 => {
                        if let Some((path, mode)) = m.iter().next() {
                            path.hash(&mut h);
                            host::hash_mode(mode, &mut h);
                        }
                    }
                    _ => {
                        let mut modes: Vec<_> = m.iter().collect();
                        modes.sort_unstable_by(|a, b| a.0.cmp(b.0));
                        for (path, mode) in modes {
                            path.hash(&mut h);
                            host::hash_mode(mode, &mut h);
                        }
                    }
                }
            }
        }
        h.finish()
    }

    /// What session `sid`'s comments and inline box on `path` in `surface` show, for single-file
    /// memoized views (`Dep::FilesDoc`, narrow `Dep::Files`).
    pub fn file_version(&self, sid: &str, surface: Surface, path: &str) -> u64 {
        use std::hash::{Hash, Hasher};
        static IDLE: Mode = Mode::Idle;
        let quiet = self.plus_quiet_on(sid, surface, path);
        let session = self.sessions.get(sid);
        let mode = session.map_or(&IDLE, |s| s.mode(surface, path));
        if !quiet && matches!(mode, Mode::Idle) && session.is_none_or(|s| s.on_file(path).next().is_none()) {
            return 0;
        }
        let mut h = std::hash::DefaultHasher::new();
        quiet.hash(&mut h);
        if let Some(s) = session {
            for c in s.on_file(path) {
                (&c.id, c.selection, &c.comment).hash(&mut h);
            }
        }
        host::hash_mode(mode, &mut h);
        h.finish()
    }

    pub fn mode(&self, spot: &Spot) -> &Mode {
        static IDLE: Mode = Mode::Idle;
        self.sessions.get(&spot.session).map_or(&IDLE, |s| s.mode(spot.surface, &spot.path))
    }

    fn mode_mut(&mut self, spot: &Spot) -> Option<&mut Mode> {
        self.sessions.get_mut(&spot.session)?.modes.get_mut(&spot.surface)?.get_mut(&spot.path)
    }

    /// The editor open at `spot`.
    pub fn draft_mut(&mut self, spot: &Spot) -> Option<&mut machine::Draft> {
        self.mode_mut(spot).and_then(Mode::draft_mut)
    }

    /// The text field of the editor open at `spot`, or the spare one.
    pub fn draft_text_mut(&mut self, spot: &Spot) -> &mut TextEdit {
        self.sessions
            .get_mut(&spot.session)
            .and_then(|s| s.modes.get_mut(&spot.surface))
            .and_then(|m| m.get_mut(&spot.path))
            .and_then(Mode::draft_mut)
            .map_or(&mut self.spare, |d| &mut d.text)
    }

    /// Whether `self` retains prunable per-session line-comment state for any session rejected by
    /// `keep` (either an empty session entry or transient open/editing UI modes).
    pub fn has_prunable_sessions(&self, keep: impl Fn(&str) -> bool) -> bool {
        self.sessions
            .iter()
            .any(|(id, sc)| !keep(id) && (sc.list.is_empty() || !sc.modes.is_empty()))
            || self.plus_quiet.as_ref().is_some_and(|q| !keep(&q.session))
            || self.mention_for.as_ref().is_some_and(|m| !keep(&m.session))
    }

    /// Releases transient UI modes (and removes empty entries) for closed session `sid`, keeping
    /// persisted `list` rows intact so reopening the session restores its saved comments.
    pub fn forget_session(&mut self, sid: &str) -> bool {
        let mut changed = false;
        if let Some(sc) = self.sessions.get_mut(sid) {
            if sc.list.is_empty() {
                self.sessions.remove(sid);
                changed = true;
            } else if !sc.modes.is_empty() {
                sc.modes.clear();
                sc.modes.shrink_to_fit();
                sc.focus = focus::Focus::default();
                changed = true;
            }
        }
        if self.plus_quiet.as_ref().is_some_and(|q| q.session == sid) {
            self.plus_quiet = None;
            changed = true;
        }
        if self.mention_for.as_ref().is_some_and(|m| m.session == sid) {
            self.mention_for = None;
            changed = true;
        }
        if changed {
            self.shrink_sessions();
        }
        changed
    }

    /// Prunes closed sessions' transient modes and empty entries across `self.sessions`.
    pub fn retain_sessions(&mut self, keep: impl Fn(&str) -> bool) -> bool {
        let mut changed = false;
        let prev = self.sessions.len();
        self.sessions.retain(|id, sc| {
            if keep(id) {
                return true;
            }
            if sc.list.is_empty() {
                return false;
            }
            if !sc.modes.is_empty() {
                sc.modes.clear();
                sc.modes.shrink_to_fit();
                sc.focus = focus::Focus::default();
                changed = true;
            }
            true
        });
        changed |= self.sessions.len() != prev;
        if self.plus_quiet.as_ref().is_some_and(|q| !keep(&q.session)) {
            self.plus_quiet = None;
            changed = true;
        }
        if self.mention_for.as_ref().is_some_and(|m| !keep(&m.session)) {
            self.mention_for = None;
            changed = true;
        }
        if changed {
            self.shrink_sessions();
        }
        changed
    }

    fn shrink_sessions(&mut self) {
        if self.sessions.is_empty() {
            self.sessions.shrink_to_fit();
        } else if self.sessions.capacity() > self.sessions.len().max(8).saturating_mul(2) {
            let len = self.sessions.len();
            self.sessions.shrink_to(len);
        }
    }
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
