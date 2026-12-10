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

pub mod focus;
pub mod host;
pub mod machine;
pub mod saved;
pub mod selection;
pub mod view;

use std::collections::HashMap;
use std::rc::Rc;

use opencode_kit::model::{CommentOrigin, FileComment, PromptComment};
use opencode_ui::popup::Menu;
use rune::machine::{Attempt, Seq};
use rune::{El, TextEdit, Tx, Waker};
use rune_kit::diff::Side;
use serde_json::Value;

pub use machine::{Mode, Range};
pub use saved::poll as poll_saved;

use crate::quote::QuoteHost;
use crate::quote::comment::{self as field, Config, FieldEffect, FieldEvent, Mention};
use crate::quote::editor::{dispatch_path_search, insert_mention, mod_only, prepare_path_search};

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
    /// Line-comments state (tracked write — callers only invoke when mutating).
    fn line_comments_mut(&mut self) -> &mut LineComments;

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
    pub session: String,
    pub surface: Surface,
    pub path: String,
}

impl Spot {
    /// Element key for this spot's open line-comment text field, unique across multi-file views.
    pub fn field_key(&self) -> String {
        use std::hash::{Hash, Hasher};
        let mut h = std::hash::DefaultHasher::new();
        (self.surface as u8, &self.path).hash(&mut h);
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
    /// A box opened or closed under a pointer that hasn't moved since: the gutter's `+` hides
    /// until it does (`LineNotes::plus_quiet`).
    pub plus_quiet: bool,
    /// What the database keeps of every session's list (`saved`).
    pub(crate) saved: saved::Saved,
}

impl LineComments {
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

/// Undo on a closed comment box's toast: it opens again where it stood, its words in it and
/// the caret after them.
pub fn restore_discarded_comment(host: &mut dyn LineCommentsHost, d: Discarded, tx: &mut Tx) {
    match d.edit {
        Some(id) => line_comment(host, &d.spot, machine::Event::EditOpened { id, range: d.selection, text: d.comment }, tx),
        None => {
            line_comment(host, &d.spot, machine::Event::DraftOpened(d.selection), tx);
            if let Some(draft) = host.line_comments_mut().draft_mut(&d.spot) {
                draft.text.replace_text(d.comment);
                let end = draft.text.text.len();
                draft.text.set_caret(end);
            }
        }
    }
}

/// Steps the mode at `spot` and carries out its effects.
pub fn line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, event: machine::Event, tx: &mut Tx) {
    tx.instant();
    let before = host.line_comments().version(&spot.session);
    let effects = {
        let modes = host
            .line_comments_mut()
            .sessions
            .entry(spot.session.clone())
            .or_default()
            .modes
            .entry(spot.surface)
            .or_default();
        if spot.surface == Surface::Narrow {
            machine::step_files(modes, &spot.path, event)
        } else {
            let mut mode = modes.remove(&spot.path).unwrap_or_default();
            let effects = machine::step(&mut mode, event).effects;
            if !matches!(mode, Mode::Idle) {
                modes.insert(spot.path.clone(), mode);
            }
            effects
        }
    };
    // A box that opens takes the keyboard from the prompt (its field mounts focused).
    if host.line_comments().mode(spot).draft().is_some_and(|d| d.text.focused) {
        host.set_composer_focused(false);
    }
    for effect in effects {
        match effect {
            machine::Effect::Sync(range) => sync_view_selection(host, spot, range),
            machine::Effect::SubmitDraft { comment, selection, send } => add_line_comment(host, spot, selection, comment, send, tx),
            machine::Effect::SubmitEdit { id, comment, selection, send } => update_line_comment(host, spot, &id, selection, comment, send, tx),
            machine::Effect::Delete { id } => remove_line_comment(host, &spot.session, &id),
            machine::Effect::Discarded { comment, selection, edit } => {
                let discarded = Discarded { spot: spot.clone(), selection, comment, edit };
                host.offer_discarded_comment(opencode_i18n::t!("rune.undo.commentDiscarded"), discarded);
            }
        }
    }
    if host.line_comments().version(&spot.session) != before {
        host.line_comments_mut().plus_quiet = true;
        tx.follow_edge();
    }
}

/// The editor field's own event at `spot` (keys, buttons, the `@` list).
pub fn line_comment_field(host: &mut dyn LineCommentsHost, spot: &Spot, event: FieldEvent, tx: &mut Tx) -> bool {
    let mode = host.line_comments().mode(spot);
    if mode.draft().is_none() {
        return false;
    }
    let editing = matches!(mode, Mode::Editing { .. });
    let (effects, handled) = {
        let LineComments { sessions, field_seq, .. } = host.line_comments_mut();
        let mode = sessions.get_mut(&spot.session).and_then(|s| s.modes.get_mut(&spot.surface)).and_then(|m| m.get_mut(&spot.path));
        let Some(draft) = mode.and_then(Mode::draft_mut) else { return false };
        field::field_step(field_seq, &mut draft.field, event)
    };
    for effect in effects {
        match effect {
            FieldEffect::Search { attempt, query, due } => {
                let ps = prepare_path_search(host, &query);
                let lc = host.line_comments_mut();
                lc.mention_for = Some(spot.clone());
                if let Some(items) = dispatch_path_search(ps, &mut lc.mention_fetch, attempt, query, due, tx) {
                    line_comment_field(host, spot, FieldEvent::Loaded { attempt, items }, tx);
                }
            }
            FieldEffect::Insert { path, token } => {
                if let Some(d) = host.line_comments_mut().mode_mut(spot).and_then(Mode::draft_mut) {
                    insert_mention(&mut d.text, &path, &token);
                }
            }
            FieldEffect::Submit { alternate } => {
                line_comment(
                    host,
                    spot,
                    if editing {
                        machine::Event::EditSubmitted { send: alternate }
                    } else {
                        machine::Event::DraftSubmitted { send: alternate }
                    },
                    tx,
                );
            }
            FieldEffect::Cancel => {
                line_comment(host, spot, if editing { machine::Event::EditCancelled } else { machine::Event::DraftCancelled }, tx);
            }
        }
    }
    handled
}

/// Tracks held `Ctrl` / `Cmd` so open file and review comment editors flip live between Comment/Save
/// and Send/Steer/Queue comment (`UP-137` `#65264`).
pub fn modifiers(host: &mut dyn LineCommentsHost, mods: rune::Mods, tx: &mut Tx) -> bool {
    let held = mod_only(mods);
    let has_change = host.line_comments().sessions.values().any(|s| {
        s.modes
            .values()
            .flat_map(|m| m.values())
            .filter_map(Mode::draft)
            .any(|d| d.field.alternate != held)
    });
    if !has_change {
        return false;
    }
    for session in host.line_comments_mut().sessions.values_mut() {
        for modes in session.modes.values_mut() {
            for mode in modes.values_mut() {
                if let Some(d) = mode.draft_mut() {
                    d.field.alternate = held;
                }
            }
        }
    }
    tx.instant();
    true
}

/// What the editor's field reads at `spot` (`LineCommentEditorConfig`): offers `Mod+Enter` direct
/// send when the session can send (`UP-137` `#65264`), and an empty draft doesn't submit.
pub fn line_comment_config(host: &dyn LineCommentsHost, spot: &Spot) -> Config {
    let blank = host.line_comments().mode(spot).draft().is_none_or(|d| d.text.text.trim().is_empty());
    Config { alternate: Some(!host.can_send_comment()), submitting: false, allow_empty: false, blank }
}

/// A view's lines: the mode holds the view's selection (`sync-selected`). The lines a view
/// already shows stay as they are, so a gesture still under way goes on.
pub(crate) fn sync_view_selection(host: &mut dyn LineCommentsHost, spot: &Spot, range: Option<Range>) {
    if host.view_selection(spot) == range {
        return;
    }
    host.set_view_selection(spot, range);
}

fn step_focus(lc: &mut LineComments, sid: &str, event: focus::Event, tx: &mut Tx) {
    let session = lc.sessions.entry(sid.to_owned()).or_default();
    for focus::Effect::WakeAt(due) in focus::step(&mut lc.focus_seq, &mut session.focus, event) {
        tx.wake_at(due);
    }
}

#[allow(clippy::too_many_arguments)]
fn store_and_attach_comment(
    host: &mut dyn LineCommentsHost, sid: &str, id: String, file: String, selection: Range,
    comment: String, preview: Option<String>, origin: Option<CommentOrigin>, tx: &mut Tx,
) -> u64 {
    let (time, now) = (host.now_ms(), tx.clock());
    {
        let lc = host.line_comments_mut();
        lc.sessions.entry(sid.to_owned()).or_default().list.push(LineComment {
            id: id.clone(), file: file.clone(), selection, comment: comment.clone(), time,
        });
        lc.saved.touch(sid);
        step_focus(lc, sid, focus::Event::Set(Some(focus::Target { file: file.clone(), id: id.clone() }), now), tx);
    }
    host.quotes_mut().push(FileComment {
        path: file, lines: Some(selection.ordered()), comment, preview, origin, id: Some(id),
    })
}

fn trim_comment_buf(buf: &mut String) {
    if buf.capacity() > 4096 && buf.len() < 512 {
        buf.shrink_to(512);
    }
}

fn update_card_comment(host: &mut dyn LineCommentsHost, id: &str, comment: &str, preview: Option<&str>) -> Option<u64> {
    let mut key = None;
    for item in &mut host.quotes_mut().items {
        if let PromptComment::File(f) = &mut item.comment
            && f.id.as_deref() == Some(id)
        {
            comment.clone_into(&mut f.comment);
            trim_comment_buf(&mut f.comment);
            if let Some(p) = preview {
                if let Some(buf) = &mut f.preview {
                    p.clone_into(buf);
                    trim_comment_buf(buf);
                } else {
                    f.preview = Some(p.to_owned());
                }
            }
            key = Some(item.key);
        }
    }
    key
}

/// `comment.add` and `composer.attach`: the comment shows under its lines and waits in the
/// composer as a card, and the view that wrote it reveals it (`focus.set`). When `send` is true
/// (`Mod+Enter`, `UP-137`), sends it straight to the session and drops it once sent.
fn add_line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, selection: Range, comment: String, send: bool, tx: &mut Tx) {
    let preview = host.line_preview(spot, selection);
    let time = host.now_ms();
    let id = {
        let lc = host.line_comments_mut();
        lc.next += 1;
        // Unique across launches, for the store that will keep comments across them.
        format!("lc-{time}-{}", lc.next)
    };
    let key = store_and_attach_comment(
        host, &spot.session, id.clone(), spot.path.clone(), selection, comment, preview, Some(spot.surface.origin()), tx,
    );
    let from = spot.field_key();
    if send && host.send_comment(key, Some(&from), tx).is_some() {
        remove_line_comment(host, &spot.session, &id);
    }
}

/// `comment.update` and `composer.update`; when `send` is true (`Mod+Enter`), sends the updated
/// comment straight to the session and drops it once sent.
fn update_line_comment(host: &mut dyn LineCommentsHost, spot: &Spot, id: &str, selection: Range, comment: String, send: bool, tx: &mut Tx) {
    let preview = host.line_preview(spot, selection);
    {
        let lc = host.line_comments_mut();
        if let Some(c) = lc.sessions.get_mut(&spot.session).and_then(|s| s.list.iter_mut().find(|c| c.id == id)) {
            c.comment.clone_from(&comment);
            trim_comment_buf(&mut c.comment);
            lc.saved.touch(&spot.session);
        }
    }
    let key = update_card_comment(host, id, &comment, preview.as_deref());
    let from = spot.field_key();
    if send && let Some(key) = key && host.send_comment(key, Some(&from), tx).is_some() {
        remove_line_comment(host, &spot.session, id);
    }
}

/// Adds a draft line comment with caller-chosen `id` into the unified session store and composer
/// cards, persisting it and revealing it via the focus machine.
#[allow(clippy::too_many_arguments)]
pub fn add_comment_with_id(
    host: &mut dyn LineCommentsHost, sid: &str, id: String, file: String,
    selection: Range, comment: String, origin: Option<CommentOrigin>, tx: &mut Tx,
) {
    let surface = if origin == Some(CommentOrigin::Review) { Surface::Review } else { Surface::Files };
    let preview = host.line_preview(&Spot { session: sid.to_owned(), surface, path: file.clone() }, selection);
    store_and_attach_comment(host, sid, id, file, selection, comment, preview, origin.or(Some(CommentOrigin::File)), tx);
}

/// Updates draft line comment `id` on session `sid` in both the unified comment store and its
/// matching composer card. Returns `true` when found.
pub fn update_comment_by_id(host: &mut dyn LineCommentsHost, sid: &str, id: &str, comment: String) -> bool {
    {
        let lc = host.line_comments_mut();
        let Some(c) = lc.sessions.get_mut(sid).and_then(|s| s.list.iter_mut().find(|c| c.id == id)) else {
            return false;
        };
        c.comment.clone_from(&comment);
        trim_comment_buf(&mut c.comment);
        lc.saved.touch(sid);
    }
    update_card_comment(host, id, &comment, None);
    true
}

/// Returns the active or pending-focus draft comment id for session `sid`.
pub fn focused_comment_id<'a>(lc: &'a LineComments, sid: &str) -> Option<&'a str> {
    let s = lc.sessions.get(sid)?;
    s.focus.active().or_else(|| s.focus.target()).map(|t| t.id.as_str())
}

/// Focuses and reveals draft comment `id` on session `sid`, or clears focus when `None`.
pub fn set_focused_comment(host: &mut dyn LineCommentsHost, sid: &str, id: Option<&str>, tx: &mut Tx) {
    let Some(id) = id else {
        let lc = host.line_comments_mut();
        lc.active_card = None;
        if let Some(session) = lc.sessions.get_mut(sid) {
            drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Reset));
        }
        return;
    };
    let Some(file) = host
        .line_comments()
        .sessions
        .get(sid)
        .and_then(|s| s.list.iter().find(|c| c.id == id))
        .map(|c| c.file.clone())
    else {
        return;
    };
    let (card_key, origin) = host
        .quotes()
        .items
        .iter()
        .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id)))
        .map(|q| (Some(q.key), q.comment.file().and_then(|f| f.origin)))
        .unwrap_or((None, None));
    host.open_comment_source(sid, &file, origin, tx);
    let now = tx.clock();
    let lc = host.line_comments_mut();
    lc.active_card = card_key;
    step_focus(lc, sid, focus::Event::Opened(focus::Target { file, id: id.to_owned() }, now), tx);
}

/// `comment.remove` and `composer.detach`.
pub fn remove_line_comment(host: &mut dyn LineCommentsHost, sid: &str, id: &str) {
    let removed_card = host
        .quotes()
        .items
        .iter()
        .find(|q| q.comment.file().is_some_and(|f| f.id.as_deref() == Some(id)))
        .map(|q| q.key);
    {
        let lc = host.line_comments_mut();
        if removed_card.is_some() && lc.active_card == removed_card {
            lc.active_card = None;
        }
        if let Some(session) = lc.sessions.get_mut(sid)
            && let Some(gone) = session.list.iter().position(|c| c.id == id).map(|i| session.list.remove(i))
        {
            drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Removed(focus::Target { file: gone.file, id: gone.id })));
            lc.saved.touch(sid);
        }
    }
    host.quotes_mut().items.retain(|q| q.comment.file().is_none_or(|f| f.id.as_deref() != Some(id)));
}

/// A sent prompt took the session's comments with it (`input.comments.clear()`).
pub fn clear_line_comments(host: &mut dyn LineCommentsHost, sid: &str) {
    let lc = host.line_comments_mut();
    if let Some(session) = lc.sessions.get_mut(sid) {
        session.list.clear();
        drop(focus::step(&mut lc.focus_seq, &mut session.focus, focus::Event::Reset));
        lc.saved.touch(sid);
    }
}

/// A composer card's click (`toggleContext`, `openComment`): it lights or goes dark, and the
/// view the comment was written in opens its file and reveals it.
pub fn open_line_comment_card(host: &mut dyn LineCommentsHost, key: u64, tx: &mut Tx) {
    tx.instant();
    {
        let lc = host.line_comments_mut();
        lc.active_card = if lc.active_card == Some(key) { None } else { Some(key) };
    }
    let Some(f) = host.quotes().items.iter().find(|q| q.key == key).and_then(|q| q.comment.file()).cloned() else { return };
    let (Some(id), Some(sid)) = (f.id.clone(), host.active_session_id().map(str::to_owned)) else { return };
    host.open_comment_source(&sid, &f.path, f.origin, tx);
    let now = tx.clock();
    step_focus(host.line_comments_mut(), &sid, focus::Event::Opened(focus::Target { file: f.path, id }, now), tx);
}

/// The composer card's remove (`onContextRemove`): the comment goes too.
pub fn remove_line_comment_card(host: &mut dyn LineCommentsHost, key: u64) {
    let Some(id) = host
        .quotes()
        .items
        .iter()
        .find(|q| q.key == key)
        .and_then(|q| q.comment.file())
        .and_then(|f| f.id.clone())
    else {
        host.quotes_mut().remove(key);
        return;
    };
    let Some(sid) = host.active_session_id().map(str::to_owned) else {
        host.quotes_mut().remove(key);
        if host.line_comments().active_card == Some(key) {
            host.line_comments_mut().active_card = None;
        }
        return;
    };
    remove_line_comment(host, &sid, &id);
    if host.line_comments().active_card == Some(key) {
        host.line_comments_mut().active_card = None;
    }
}

/// A comment's lines as a diff's selection of file `file`.
pub fn diff_selection(file: usize, r: Range) -> rune_kit::diff::LineRange {
    use rune_kit::diff::{LineRange, LineRef};
    let side = r.side.unwrap_or(Side::New);
    LineRange { file, start: LineRef::new(side, r.start), end: LineRef::new(r.end_side.unwrap_or(side), r.end) }
}

/// Lands the editors' `@` searches, reveals a comment a card or a new comment asked for, and
/// lets a lapsed request go.
pub fn poll(host: &mut dyn LineCommentsHost, tx: &mut Tx) -> bool {
    let mut changed = selection::dispatch(host, selection::Event::Tick(tx.clock()), tx);
    let fetched = {
        let lc = host.line_comments();
        lc.mention_fetch.take().and_then(|res| Some((res, lc.mention_for.clone()?)))
    };
    if let Some(((attempt, items), spot)) = fetched {
        line_comment_field(host, &spot, items.map_or(FieldEvent::Failed { attempt }, |items| FieldEvent::Loaded { attempt, items }), tx);
        changed = true;
    }
    let now = tx.clock();
    let spots: Vec<Spot> = host
        .line_comments()
        .sessions
        .iter()
        .flat_map(|(sid, c)| c.modes.iter().flat_map(move |(surface, m)| m.iter().map(move |(path, mode)| (sid, *surface, path, mode))))
        .filter_map(|(sid, surface, path, mode)| match mode.draft().map(|d| &d.field.mention) {
            Some(Mention::Loading { due, .. }) if now + 1e-9 >= *due => Some(Spot { session: sid.clone(), surface, path: path.clone() }),
            _ => None,
        })
        .collect();
    for spot in spots {
        let attempt = host.line_comments().mode(&spot).draft().map(|d| d.field.attempt).unwrap_or_default();
        line_comment_field(host, &spot, FieldEvent::Failed { attempt }, tx);
        changed = true;
    }
    changed | host::reveal(host, tx)
}
