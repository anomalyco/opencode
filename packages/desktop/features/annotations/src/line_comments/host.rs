//! The line comments of a session's file in one view: what the code and diff views ask
//! (`opencode_code_view::notes::LineNotes`), and the hand-offs a view takes part in: revealing a
//! comment a card or a new comment asked for (`comment.focus`), and showing a mode's lines
//! selected again after the view reloaded them (a changed diff, a reread file).

use std::cell::Cell;
use std::hash::{Hash, Hasher};
use std::rc::Rc;

use opencode_code_view::notes::{Handoff, LineNotes, diff_range};
use opencode_code_view::{CodeDocState, DiffDocState, FileLineSelection};
use opencode_kit::servers::ServerKey;
use rune::machine::Seq;
use rune::{El, Tx};
use rune_kit::diff::Side;
use session_view::palette::Pal;

use super::machine::{Event, Mode};
use super::selection;
use super::{
    LineComments, LineCommentsHost, Range, Spot, Surface, focus, line_comment, resolve_bucket,
    sync_view_selection,
};

/// A view's line comments: `(server, session)`'s, in `surface`.
///
/// Implements [`LineNotes<H>`] for any host `H: LineCommentsHost + 'static` so viewers can pass
/// `Notes::new(server, session_id, surface)` with no type arguments.
pub struct Notes {
    pub server: ServerKey,
    pub session: String,
    pub surface: Surface,
    /// Maps a view path to its stored comment key (identity when absent): a multi-root review
    /// view passes `@root/rel` paths while comments keep canonical workspace keys.
    key: Option<Rc<dyn Fn(&str) -> String>>,
}

impl Notes {
    pub fn new(server: ServerKey, session: &str, surface: Surface) -> Rc<Notes> {
        Rc::new(Notes { server, session: session.to_owned(), surface, key: None })
    }

    /// Notes whose view paths map to stored comment keys through `key`.
    pub fn mapped(server: ServerKey, session: &str, surface: Surface, key: Rc<dyn Fn(&str) -> String>) -> Rc<Notes> {
        Rc::new(Notes { server, session: session.to_owned(), surface, key: Some(key) })
    }

    fn canonical(&self, path: &str) -> String {
        match &self.key {
            Some(map) => map(path),
            None => path.to_owned(),
        }
    }

    fn spot(&self, host: &dyn LineCommentsHost, path: &str) -> Spot {
        Spot { server: resolve_bucket(host, &self.server), session: self.session.clone(), surface: self.surface, path: path.to_owned() }
    }

    /// Resolves this view's [`Spot`] for `path` using `host`'s canonical server bucket.
    #[cfg(target_arch = "wasm32")]
    pub fn spot_for(&self, host: &dyn LineCommentsHost, path: &str) -> Spot {
        self.spot(host, path)
    }
}

fn text_selection_impl(
    notes: &Notes,
    host: &mut dyn LineCommentsHost,
    viewer: &str,
    dragging: bool,
    selected: Option<(&str, Range, bool)>,
    tx: &mut Tx,
) {
    let event = if dragging {
        selection::Event::Press
    } else if let Some((path, range, backward)) = selected {
        selection::Event::Release(
            selection::Offer { spot: notes.spot(host, path), range, viewer: viewer.to_owned(), backward },
            tx.clock(),
        )
    } else {
        selection::Event::Clear
    };
    selection::dispatch(host, event, tx);
}

fn version_impl(notes: &Notes, host: &dyn LineCommentsHost, path: &str) -> u64 {
    let mut h = std::hash::DefaultHasher::new();
    let lc = host.line_comments();
    (
        lc.file_version_matching(&notes.server, &notes.session, notes.surface, path, |a, b| host.same_peer_key(a, b)),
        host.spellcheck(),
    )
        .hash(&mut h);
    h.finish()
}

fn commented_impl(notes: &Notes, host: &dyn LineCommentsHost, path: &str, side: Side, line: u32) -> bool {
    host.line_comments()
        .session_matching(&notes.server, &notes.session, |a, b| host.same_peer_key(a, b))
        .is_some_and(|c| c.on_file(path).any(|c| c.selection.contains(line, Some(side))))
}

fn handoff_impl(notes: &Notes, host: &mut dyn LineCommentsHost, path: &str, h: Handoff, tx: &mut Tx) {
    let spot = notes.spot(host, path);
    match h {
        Handoff::Selected(r) => line_comment(host, &spot, Event::LineSelected(r), tx),
        Handoff::Ended(r) => line_comment(host, &spot, Event::SelectionEnded(r), tx),
        // Desktop's file view lets an empty box go and leaves the line lit; its diff view,
        // whose selection the mode controls, keeps both (Pierre's `pendingSingleLineUnselect`
        // ends with the controlled range).
        Handoff::Unselected(line) if notes.surface == Surface::Files => {
            line_comment(host, &spot, Event::LineSelected(None), tx);
            if matches!(host.line_comments().mode(&spot), Mode::Idle) {
                sync_view_selection(host, &spot, Some(line));
            }
        }
        Handoff::Unselected(line) => {
            sync_view_selection(host, &spot, Some(line));
            line_comment(host, &spot, Event::SelectionEnded(Some(line)), tx);
        }
    }
}

fn plus_impl(notes: &Notes, host: &mut dyn LineCommentsHost, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
    let spot = notes.spot(host, path);
    let current = host.line_comments().mode(&spot).gutter_selected();
    let range = current.filter(|r| r.contains(line, side)).unwrap_or(Range::line(line, side));
    line_comment(host, &spot, Event::DraftOpened(range), tx);
}

/// Trait-object entry point for [`LineNotes::text_selection`] on `wasm32` split boundaries.
#[cfg(target_arch = "wasm32")]
pub fn text_selection_dyn(
    notes: &Notes,
    host: &mut dyn LineCommentsHost,
    viewer: &str,
    dragging: bool,
    selected: Option<(&str, Range, bool)>,
    tx: &mut Tx,
) {
    text_selection_impl(notes, host, viewer, dragging, selected, tx);
}

/// Trait-object entry point for [`LineNotes::handoff`] on `wasm32` split boundaries.
#[cfg(target_arch = "wasm32")]
pub fn handoff_dyn(notes: &Notes, host: &mut dyn LineCommentsHost, path: &str, h: Handoff, tx: &mut Tx) {
    handoff_impl(notes, host, path, h, tx);
}

/// Trait-object entry point for [`LineNotes::plus`] on `wasm32` split boundaries.
#[cfg(target_arch = "wasm32")]
pub fn plus_dyn(notes: &Notes, host: &mut dyn LineCommentsHost, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
    plus_impl(notes, host, path, side, line, tx);
}

fn pointer_moved_impl(host: &mut dyn LineCommentsHost, tx: &mut Tx) {
    if host.line_comments().plus_quiet.is_none() {
        tx.live_only();
        return;
    }
    host.line_comments_mut().plus_quiet = None;
}

impl<H: LineCommentsHost + 'static> LineNotes<H> for Notes {
    fn text_selection(&self, s: &mut H, viewer: &str, dragging: bool, selected: Option<(&str, Range, bool)>, tx: &mut Tx) {
        let mapped = selected.map(|(path, range, backward)| (self.canonical(path), range, backward));
        text_selection_impl(self, s, viewer, dragging, mapped.as_ref().map(|(path, range, backward)| (path.as_str(), *range, *backward)), tx);
    }

    fn version(&self, s: &H, path: &str) -> u64 {
        version_impl(self, s, &self.canonical(path))
    }

    fn commented(&self, s: &H, path: &str, side: Side, line: u32) -> bool {
        commented_impl(self, s, &self.canonical(path), side, line)
    }

    fn commented_lines(&self, s: &H, path: &str) -> Vec<(Side, u32)> {
        let path = self.canonical(path);
        s.line_comments()
            .session_matching(&self.server, &self.session, |a, b| s.same_peer_key(a, b))
            .map(|c| c.on_file(&path).map(|it| (it.selection.anchor_side(), it.selection.anchor_line())).collect())
            .unwrap_or_default()
    }

    fn saved_comments_version(&self, s: &H, path: &str) -> u64 {
        let path = self.canonical(path);
        let mut h = std::hash::DefaultHasher::new();
        if let Some(session) = s.line_comments().session_matching(&self.server, &self.session, |a, b| s.same_peer_key(a, b)) {
            for c in session.on_file(&path) {
                (c.selection.anchor_side(), c.selection.anchor_line()).hash(&mut h);
            }
        }
        h.finish()
    }

    fn annotations(&self, s: &H, p: &Pal, path: &str, side: Side, line: u32) -> Vec<El> {
        let path = self.canonical(path);
        super::view::annotations::<H>(s, p, &self.spot(s, &path), side, line)
    }

    fn has_annotations(&self, s: &H, _p: &Pal, path: &str, side: Side, line: u32) -> bool {
        s.line_comments().session_matching(&self.server, &self.session, |a, b| s.same_peer_key(a, b)).is_some_and(|c| {
            c.on_file(path).any(|it| it.selection.anchor_side() == side && it.selection.anchor_line() == line)
                || c.mode(self.surface, path).draft_range().is_some_and(|r| r.anchor_side() == side && r.anchor_line() == line)
        })
    }

    fn handoff(&self, s: &mut H, path: &str, h: Handoff, tx: &mut Tx) {
        let path = self.canonical(path);
        handoff_impl(self, s, &path, h, tx);
    }

    fn plus(&self, s: &mut H, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
        let path = self.canonical(path);
        plus_impl(self, s, &path, side, line, tx);
    }

    fn plus_quiet(&self, s: &H) -> bool {
        s.line_comments().plus_quiet_for_matching(&self.server, &self.session, self.surface, |a, b| s.same_peer_key(a, b))
    }

    fn plus_quiet_on(&self, s: &H, path: &str) -> bool {
        let path = self.canonical(path);
        s.line_comments().plus_quiet_on_matching(&self.server, &self.session, self.surface, &path, |a, b| s.same_peer_key(a, b))
    }

    fn pointer_moved(&self, s: &mut H, tx: &mut Tx) {
        pointer_moved_impl(s, tx);
    }

    fn pose_quiet(&self, s: &H, path: &str) -> bool {
        let path = self.canonical(path);
        pose_quiet_matching(s.line_comments(), &self.server, &self.session, self.surface, &path, |a, b| s.same_peer_key(a, b))
    }
}

/// No native text selection in flight or offered, and on `path` in `(server, session)`'s
/// `surface`: no saved comment, selected lines, draft or comment editor (`Mode::Idle`), and no
/// reveal. Hosts that cache a view by other dependencies read `lc` tracked, so any of these
/// changing rebuilds the view (`C9-2` `PoseOnly` scroll pilot).
pub fn pose_quiet(lc: &super::LineComments, server: &ServerKey, session: &str, surface: Surface, path: &str) -> bool {
    pose_quiet_matching(lc, server, session, surface, path, |a, b| a == b)
}

/// Like [`pose_quiet`], matching equivalent peer keys via `same_peer`.
pub fn pose_quiet_matching(
    lc: &super::LineComments, server: &ServerKey, session: &str, surface: Surface, path: &str,
    same_peer: impl Fn(&ServerKey, &ServerKey) -> bool,
) -> bool {
    matches!(lc.selection, selection::State::Idle)
        && lc.session_matching(server, session, same_peer).is_none_or(|c| {
            c.focus.target().is_none()
                && matches!(c.mode(surface, path), Mode::Idle)
                && c.on_file(path).next().is_none()
        })
}

pub(super) fn hash_mode(mode: &Mode, h: &mut impl Hasher) {
    std::mem::discriminant(mode).hash(h);
    mode.selected().hash(h);
    if let Some(d) = mode.draft() {
        let subs = rune::spell::system_substitution_prefs();
        (&d.text, d.field.alternate, d.height.map(f32::to_bits)).hash(h);
        (d.field.mention.items(), d.field.mention.active(), subs.smart_period, subs.text_replacement).hash(h);
    }
    if let Mode::Viewing { id, .. } | Mode::Editing { id, .. } = mode {
        id.hash(h);
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct ModeSummary {
    rev: u64,
    pub(super) any_mode: bool,
    any_review: bool,
}

/// Cached outcome of `Mention::Loading` scans, fenced by `LineComments::field_seq`
/// (`opencode_ui::compact_comment::field_step` is the sole entry into `Mention::Loading` and
/// always advances `field_seq`).
#[derive(Clone, Copy, Default)]
pub(super) enum MentionCache {
    #[default]
    Unknown,
    Empty(Seq),
    Due { seq: Seq, due: f64 },
}

/// Interior-mutable poll certificates on [`LineComments`] so steady-state frames skip nested
/// `by_server -> sessions -> modes -> files` walks without bumping the reactive slot.
#[derive(Default)]
pub(super) struct PollCache {
    mode_summary: Cell<Option<ModeSummary>>,
    /// `Some(seq)` certifies zero `Focus::Pending` targets at `LineComments::focus_seq`
    /// (`focus::step` always advances `focus_seq` when entering `Focus::Pending`).
    focus_clean_seq: Cell<Option<Seq>>,
    mention: Cell<MentionCache>,
    resync_stamp: Cell<Option<(u64, u64)>>,
}

impl PollCache {
    pub(super) fn invalidate_mention(&self) {
        self.mention.set(MentionCache::Unknown);
    }

    #[cfg(target_arch = "wasm32")]
    pub(super) fn clear_focus_clean(&self) {
        self.focus_clean_seq.set(None);
    }

    pub(super) fn mentions_need_scan(&self, seq: Seq, now: f64) -> bool {
        match self.mention.get() {
            MentionCache::Empty(s) => s != seq,
            MentionCache::Due { seq: s, due } => s != seq || now.is_nan() || now + 1e-9 >= due,
            MentionCache::Unknown => true,
        }
    }

    pub(super) fn set_mention_scan(&self, state: MentionCache) {
        self.mention.set(state);
    }
}

impl LineComments {
    pub(super) fn bump_modes(&mut self) {
        self.mode_rev = self.mode_rev.wrapping_add(1);
        self.poll.resync_stamp.set(None);
        self.poll.invalidate_mention();
    }

    pub(super) fn mode_summary(&self) -> ModeSummary {
        if let Some(cached) = self.poll.mode_summary.get()
            && cached.rev == self.mode_rev
        {
            return cached;
        }
        let mut any_mode = false;
        let mut any_review = false;
        'scan: for sessions in self.by_server.values() {
            for s in sessions.values() {
                for (&surface, m) in &s.modes {
                    if m.values().any(|mode| mode.selected().is_some()) {
                        any_mode = true;
                        if surface == Surface::Review {
                            any_review = true;
                            break 'scan;
                        }
                    }
                }
            }
        }
        let summary = ModeSummary { rev: self.mode_rev, any_mode, any_review };
        self.poll.mode_summary.set(Some(summary));
        summary
    }

    /// Whether any session holds a non-idle mode on [`Surface::Review`], cached by mode revision
    /// so host resync stamps can skip panel-visibility checks when none exist.
    pub fn has_review_mode(&self) -> bool {
        self.mode_summary().any_review
    }

    pub(super) fn has_pending_focus(&self) -> bool {
        if self.poll.focus_clean_seq.get() == Some(self.focus_seq) {
            return false;
        }
        let pending = self
            .by_server
            .values()
            .any(|sessions| sessions.values().any(|c| c.focus.target().is_some()));
        if !pending {
            self.poll.focus_clean_seq.set(Some(self.focus_seq));
        }
        pending
    }
}

/// Reveals the comment a session asked for in a view that shows its file (`focusComment`, the
/// review's focus driver), and acknowledges it; lets a lapsed request go; and shows each mode's
/// lines selected in a view that lost them to a reload.
pub fn reveal(host: &mut dyn LineCommentsHost, tx: &mut Tx) -> bool {
    let mut changed = false;
    let has_pending = host.line_comments_untracked().has_pending_focus();
    if has_pending {
        let now = tx.clock();
        let pending: Vec<(ServerKey, String, focus::Target, rune::machine::Attempt, f64)> = host
            .line_comments_untracked()
            .by_server
            .iter()
            .flat_map(|(srv, sessions)| {
                sessions.iter().filter_map(move |(sid, c)| {
                    let (attempt, due) = c.focus.deadline()?;
                    Some((srv.clone(), sid.clone(), c.focus.target()?.clone(), attempt, due))
                })
            })
            .collect();
        for (server, sid, target, attempt, due) in pending {
            if now + 1e-3 >= due {
                let lc = host.line_comments_mut();
                if let Some(c) = lc.by_server.get_mut(&server).and_then(|m| m.get_mut(&sid)) {
                    drop(focus::step(&mut lc.focus_seq, &mut c.focus, focus::Event::TimedOut { attempt, now }));
                    lc.poll.focus_clean_seq.set(None);
                }
                changed = true;
                continue;
            }
            let active = host.active_server();
            if !host.same_peer_key(&server, &active) {
                continue;
            }
            let Some(surface) = host.showing_surface(&server, &sid, &target.file) else { continue };
            let Some(range) = host
                .line_comments_untracked()
                .by_server
                .get(&server)
                .and_then(|m| m.get(&sid))
                .and_then(|c| c.list.iter().find(|c| c.id == target.id))
                .map(|c| c.selection)
            else {
                continue;
            };
            let spot = Spot {
                server: server.clone(),
                session: sid.clone(),
                surface,
                path: target.file.clone(),
            };
            if !host.spot_on_active_server(&spot) {
                continue;
            }
            line_comment(host, &spot, Event::CommentFocused { id: target.id.clone(), range }, tx);
            host.scroll_to_lines(&spot, range, tx);
            let lc = host.line_comments_mut();
            if let Some(c) = lc.by_server.get_mut(&server).and_then(|m| m.get_mut(&sid)) {
                drop(focus::step(&mut lc.focus_seq, &mut c.focus, focus::Event::Set(None, now)));
                lc.poll.focus_clean_seq.set(None);
            }
            changed = true;
        }
        if changed {
            let _ = host.line_comments_untracked().has_pending_focus();
        }
        host.line_comments_untracked().sync_focus_wake(tx);
    } else {
        host.line_comments_untracked().cancel_focus_wake(tx);
    }
    resync(host);
    changed
}

/// A view that reloaded its lines (a changed diff, a reread file) shows the mode's lines again,
/// as Desktop hands its viewer `selectedLines` on every render.
fn resync(host: &mut dyn LineCommentsHost) {
    let (mode_rev, any) = {
        let lc = host.line_comments_untracked();
        (lc.mode_rev, lc.mode_summary().any_mode)
    };
    if !any {
        host.line_comments_untracked().poll.resync_stamp.set(None);
        return;
    }
    let pre = host.selection_resync_stamp();
    if pre != 0 && host.line_comments_untracked().poll.resync_stamp.get() == Some((mode_rev, pre)) {
        return;
    }
    let mut wanted = Vec::new();
    {
        let ro: &dyn LineCommentsHost = &*host;
        let active = ro.active_server();
        let mut probe = Spot {
            server: active.clone(),
            session: String::new(),
            surface: Surface::Files,
            path: String::new(),
        };
        for (server, sessions) in &ro.line_comments_untracked().by_server {
            if !ro.same_peer_key(server, &active) {
                continue;
            }
            probe.server = server.clone();
            for (sid, c) in sessions {
                if c.modes.is_empty() {
                    continue;
                }
                let mut session_set = false;
                for (&surface, m) in &c.modes {
                    if m.is_empty() {
                        continue;
                    }
                    probe.surface = surface;
                    for (path, mode) in m {
                        let Some(range) = mode.selected() else { continue };
                        if surface == Surface::Review
                            && ro.showing_surface(server, sid, path) != Some(Surface::Review)
                        {
                            continue;
                        }
                        if !session_set {
                            probe.session.clear();
                            probe.session.push_str(sid);
                            session_set = true;
                        }
                        probe.path.clear();
                        probe.path.push_str(path);
                        if !ro.spot_on_active_server(&probe) {
                            continue;
                        }
                        if surface == Surface::Review && ro.view_selection_on_other_file(&probe) {
                            continue;
                        }
                        if ro.view_selection(&probe) != Some(range) {
                            wanted.push((probe.clone(), range));
                        }
                    }
                }
            }
        }
    }
    let mut mutated = false;
    for (spot, range) in wanted {
        if !host.spot_on_active_server(&spot) {
            continue;
        }
        if spot.surface == Surface::Review && host.view_selection_on_other_file(&spot) {
            continue;
        }
        let before = host.view_selection(&spot);
        if before != Some(range) {
            host.set_view_selection(&spot, Some(range));
            if host.view_selection(&spot) != before {
                mutated = true;
            }
        }
    }
    let post = if pre != 0 && !mutated { host.selection_resync_stamp() } else { 0 };
    let lc = host.line_comments_untracked();
    lc.poll.resync_stamp.set((pre != 0 && pre == post && lc.mode_rev == mode_rev).then_some((mode_rev, post)));
}

/// Reads the highlighted line range of a [`CodeDocState`] in [`Range`] form.
pub fn code_doc_selection(doc: &CodeDocState) -> Option<Range> {
    doc.selection().map(|l| Range { start: l.start, end: l.end, side: None, end_side: None })
}

/// Applies `range` to a [`CodeDocState`]'s line selection.
pub fn set_code_doc_selection(doc: &mut CodeDocState, range: Option<Range>) {
    doc.set_selection(range.map(|r| FileLineSelection { start: r.start, end: r.end }));
}

/// Formats up to two preview lines (`previewSelectedLines`) from a [`CodeDocState`].
pub fn code_doc_preview(doc: &CodeDocState, range: Range) -> Option<String> {
    let (a, b) = range.ordered();
    let lines: Vec<String> = (a.max(1)..=b).take(2).map(|n| doc.line(n).unwrap_or("").to_owned()).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Scrolls a Files viewer [`CodeDocState`] to the start of `range`.
pub fn scroll_code_doc(doc: &mut CodeDocState, session: &str, path: &str, range: Range, tx: &mut Tx) {
    let key = format!("file-code-{session}-{path}-scroll");
    doc.scroll_to_line(&key, range.ordered().0, false, tx);
}

/// Reads the highlighted line range of a [`DiffDocState`] in [`Range`] form.
pub fn diff_doc_selection(diffs: &DiffDocState) -> Option<Range> {
    diffs.selection().map(diff_range)
}

/// Reads the highlighted line range of a [`DiffDocState`] for `path` in [`Range`] form.
pub fn diff_doc_file_selection(diffs: &DiffDocState, path: &str) -> Option<Range> {
    let file = diffs.file_index(path)?;
    diffs.selection().filter(|s| s.file == file).map(diff_range)
}

/// Applies `range` to a [`DiffDocState`]'s selection for file `path`.
pub fn set_diff_doc_selection(diffs: &mut DiffDocState, path: &str, range: Option<Range>) {
    let Some(file) = diffs.file_index(path) else { return };
    diffs.state.set_selection(range.map(|r| super::diff_selection(file, r)));
}

/// Formats up to two preview lines (`previewSelectedLines`) from a [`DiffDocState`] for `path`.
pub fn diff_doc_preview(diffs: &DiffDocState, path: &str, range: Range) -> Option<String> {
    let (a, b) = range.ordered();
    let f = diffs.file_index(path)?;
    let side = range.anchor_side();
    let lines: Vec<String> = (a.max(1)..=b).take(2).map(|n| diffs.side_line(f, side, n).unwrap_or("").to_owned()).collect();
    (!lines.is_empty()).then(|| lines.join("\n"))
}

/// Scrolls a Review viewer [`DiffDocState`] to the start of `range` in `path`.
pub fn scroll_diff_doc(diffs: &mut DiffDocState, path: &str, range: Range, tx: &mut Tx) {
    let Some(f) = diffs.file_index(path) else { return };
    tx.instant(); diffs.state.scroll_to_line(f, rune_kit::diff::LineRef::new(range.side.unwrap_or(Side::New), range.ordered().0), tx);
}
