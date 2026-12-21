//! Plain-function-pointer vtable and `#[rune::split("annotations")]` boundary payload for
//! `opencode-feature-annotations`, plus the split-`wasm32` shadowing `Notes` wrapper that keeps
//! `impl LineNotes<App>` for upstream `host::Notes` out of `workspace_code` and `main.wasm`.

#![deny(unsafe_code)]

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::hash::{DefaultHasher, Hash, Hasher};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use std::rc::Rc;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_code_view::notes::{Handoff, LineNotes};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use opencode_feature_annotations::line_comments::Surface;
use opencode_feature_annotations::line_comments::{self, Discarded, Range, Spot, machine, selection};
use opencode_feature_annotations::quote::comment::{Anchor, Config, FieldEvent};
use opencode_feature_annotations::quote::{self, SelectionUpdate, SendResult};
use opencode_kit::model::CommentOrigin;
use opencode_kit::servers::ServerKey;
use rune::{Cx, El, Mods, SelectionChange, TextMark, Tx, Waker};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use rune_kit::diff::Side;
use serde_json::Value;
use session_view::palette::Pal;

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::{ANNOTATIONS_SPLIT, lazy, pending, ready_module};
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
use super::super::LINE_COMMENTS;
use crate::App;

/// Packed input for `add_comment_with_id` so internal helpers stay within the 7-parameter cap.
pub(crate) struct AddCommentArgs {
    pub(crate) server: ServerKey,
    pub(crate) sid: String,
    pub(crate) id: String,
    pub(crate) file: String,
    pub(crate) selection: Range,
    pub(crate) comment: String,
    pub(crate) origin: Option<CommentOrigin>,
}

type MarkdownSelectionFn = for<'a> fn(&mut App, &str, &str, &str, SelectionUpdate<'a>, &mut Tx);
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
type NotesTextSelectionFn = fn(&Notes, &mut App, &str, bool, Option<(&str, Range, bool)>, &mut Tx);

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
#[derive(Clone, Copy)]
pub(super) struct NotesVtable {
    pub(super) text_selection: NotesTextSelectionFn,
    pub(super) version: fn(&Notes, &App, &str) -> u64,
    pub(super) commented: fn(&Notes, &App, &str, Side, u32) -> bool,
    pub(super) commented_lines: fn(&Notes, &App, &str) -> Vec<(Side, u32)>,
    pub(super) saved_version: fn(&Notes, &App, &str) -> u64,
    pub(super) annotations: fn(&Notes, &App, &Pal, &str, Side, u32) -> Vec<El>,
    pub(super) has_annotations: fn(&Notes, &App, &Pal, &str, Side, u32) -> bool,
    pub(super) handoff: fn(&Notes, &mut App, &str, Handoff, &mut Tx),
    pub(super) plus: fn(&Notes, &mut App, &str, Option<Side>, u32, &mut Tx),
    pub(super) plus_quiet: fn(&Notes, &App) -> bool,
    pub(super) plus_quiet_on: fn(&Notes, &App, &str) -> bool,
    pub(super) pointer_moved: fn(&Notes, &mut App, &mut Tx),
    pub(super) pose_quiet: fn(&Notes, &App, &str) -> bool,
}

/// `Copy` vtable of plain function pointers returned across `#[rune::split("annotations")]`.
#[derive(Clone, Copy)]
pub(crate) struct AnnotationsModule {
    pub(super) init_state: fn(&mut App, Option<Waker>),
    pub(super) lc_add_with_id: fn(&mut App, AddCommentArgs, &mut Tx),
    pub(super) lc_update_by_id: fn(&mut App, &ServerKey, &str, &str, String) -> bool,
    pub(super) lc_set_focused: fn(&mut App, &ServerKey, &str, Option<&str>, &mut Tx),
    pub(super) lc_remove: fn(&mut App, &ServerKey, &str, &str),
    pub(super) lc_clear: fn(&mut App, &ServerKey, &str),
    pub(super) lc_open_card: fn(&mut App, u64, &mut Tx),
    pub(super) lc_remove_card: fn(&mut App, u64),
    pub(super) lc_restore_discarded: fn(&mut App, Discarded, &mut Tx),
    pub(super) lc_event: fn(&mut App, &Spot, machine::Event, &mut Tx),
    pub(super) lc_field: fn(&mut App, &Spot, FieldEvent, &mut Tx) -> bool,
    pub(super) lc_config: fn(&App, &Spot) -> Config,
    pub(super) lc_modifiers: fn(&mut App, Mods, &mut Tx) -> bool,
    pub(super) lc_poll: fn(&mut App, &mut Tx) -> bool,
    pub(super) lc_poll_saved: fn(&mut App) -> bool,
    pub(super) lc_selection_dispatch: fn(&mut App, selection::Event, &mut Tx) -> bool,
    pub(super) lc_selection_toolbar: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(super) notes: NotesVtable,
    pub(crate) quote_chips: fn(&App, &Pal) -> Vec<El>,
    pub(crate) quote_editor_modifiers: fn(&mut App, Mods, &mut Tx) -> bool,
    pub(crate) quote_editor_view: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) quote_editor_open: fn(&mut App, u64, Option<Anchor>),
    #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
    pub(crate) quote_editor_close: fn(&mut App, bool),
    #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
    pub(crate) quote_add: fn(&mut App, bool, &mut Tx),
    pub(crate) quote_can_quote: fn(&App, &str) -> bool,
    pub(crate) quote_can_quote_active_markdown: fn(&App) -> bool,
    pub(crate) quote_dismiss: fn(&mut App, &mut Tx) -> bool,
    pub(crate) quote_markdown_selection_changed: MarkdownSelectionFn,
    pub(crate) quote_marks: fn(&App) -> Vec<TextMark>,
    pub(crate) quote_poll: fn(&mut App, f64, &mut Tx) -> bool,
    pub(crate) quote_active_markdown: fn(&mut App, &mut Tx) -> bool,
    pub(crate) quote_selected: fn(&mut App, &str, &mut Tx),
    pub(crate) quote_selected_from: fn(&mut App, &str, Value, bool, Option<Anchor>, &mut Tx),
    pub(crate) quote_selected_in: fn(&App, &str) -> Option<String>,
    pub(crate) quote_selection_changed: fn(&mut App, &SelectionChange, &mut Tx),
    pub(crate) quote_send_result: fn(&mut App, &str, SendResult),
    pub(crate) quote_toolbar: fn(&App, &Pal, &mut Cx<App>) -> Option<El>,
    pub(crate) quote_typed: fn(&mut App, &mut Tx),
}

fn init_state_impl(s: &mut App, waker: Option<Waker>) {
    if let Some(w) = waker {
        quote::setup(s, w.clone());
        line_comments::setup(s, w);
    }
}

fn add_comment_impl(s: &mut App, a: AddCommentArgs, tx: &mut Tx) {
    line_comments::add_comment_with_id(s, &a.server, &a.sid, a.id, a.file, a.selection, a.comment, a.origin, tx);
}

fn markdown_selection_impl(s: &mut App, sid: &str, path: &str, scroll_key: &str, up: SelectionUpdate<'_>, tx: &mut Tx) {
    quote::markdown_selection_changed(s, sid, path, scroll_key, up, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn notes_text_selection_impl(n: &Notes, s: &mut App, v: &str, drag: bool, sel: Option<(&str, Range, bool)>, tx: &mut Tx) {
    LineNotes::text_selection(&n.inner, s, v, drag, sel, tx);
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
fn build_notes_vtable() -> NotesVtable {
    NotesVtable {
        text_selection: notes_text_selection_impl,
        version: |n, s, path| LineNotes::version(&n.inner, s, path),
        commented: |n, s, path, side, line| LineNotes::commented(&n.inner, s, path, side, line),
        commented_lines: |n, s, path| LineNotes::commented_lines(&n.inner, s, path),
        saved_version: |n, s, path| LineNotes::saved_comments_version(&n.inner, s, path),
        annotations: |n, s, p, path, side, line| LineNotes::annotations(&n.inner, s, p, path, side, line),
        has_annotations: |n, s, p, path, side, line| LineNotes::has_annotations(&n.inner, s, p, path, side, line),
        handoff: |n, s, path, h, tx| LineNotes::handoff(&n.inner, s, path, h, tx),
        plus: |n, s, path, side, line, tx| LineNotes::plus(&n.inner, s, path, side, line, tx),
        plus_quiet: |n, s| LineNotes::plus_quiet(&n.inner, s),
        plus_quiet_on: |n, s, path| LineNotes::plus_quiet_on(&n.inner, s, path),
        pointer_moved: |n, s, tx| LineNotes::pointer_moved(&n.inner, s, tx),
        pose_quiet: |n, s, path| LineNotes::pose_quiet(&n.inner, s, path),
    }
}

pub(super) fn build_module() -> AnnotationsModule {
    AnnotationsModule {
        init_state: init_state_impl,
        lc_add_with_id: add_comment_impl,
        lc_update_by_id: |s, srv, sid, id, c| line_comments::update_comment_by_id(s, srv, sid, id, c),
        lc_set_focused: |s, srv, sid, id, tx| line_comments::set_focused_comment(s, srv, sid, id, tx),
        lc_remove: |s, srv, sid, id| line_comments::remove_line_comment(s, srv, sid, id),
        lc_clear: |s, srv, sid| line_comments::clear_line_comments(s, srv, sid),
        lc_open_card: |s, key, tx| line_comments::open_line_comment_card(s, key, tx),
        lc_remove_card: |s, key| line_comments::remove_line_comment_card(s, key),
        lc_restore_discarded: |s, d, tx| line_comments::restore_discarded_comment(s, d, tx),
        lc_event: |s, spot, ev, tx| line_comments::line_comment(s, spot, ev, tx),
        lc_field: |s, spot, ev, tx| line_comments::line_comment_field(s, spot, ev, tx),
        lc_config: |s, spot| line_comments::line_comment_config(s, spot),
        lc_modifiers: |s, mods, tx| line_comments::modifiers(s, mods, tx),
        lc_poll: |s, tx| line_comments::poll(s, tx),
        lc_poll_saved: |s| line_comments::poll_saved(s),
        lc_selection_dispatch: |s, ev, tx| selection::dispatch(s, ev, tx),
        lc_selection_toolbar: selection::toolbar::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        notes: build_notes_vtable(),
        quote_chips: quote::cards::chips::<App>,
        quote_editor_modifiers: |s, mods, tx| quote::editor::modifiers(s, mods, tx),
        quote_editor_view: quote::editor::view::<App>,
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        quote_editor_open: |s, key, anchor| quote::editor::open(s, key, anchor),
        #[cfg(all(target_arch = "wasm32", rune_wasm_split))]
        quote_editor_close: |s, focus| quote::editor::close(s, focus),
        #[cfg(all(not(target_arch = "wasm32"), feature = "stories"))]
        quote_add: |s, comment, tx| quote::add(s, comment, tx),
        quote_can_quote: |s, selected| quote::can_quote(s, selected),
        quote_can_quote_active_markdown: |s| quote::can_quote_active_markdown(s),
        quote_dismiss: |s, tx| quote::dismiss(s, tx),
        quote_markdown_selection_changed: markdown_selection_impl,
        quote_marks: |s| quote::marks(s),
        quote_poll: |s, now, tx| quote::poll(s, now, tx),
        quote_active_markdown: |s, tx| quote::quote_active_markdown(s, tx),
        quote_selected: |s, selected, tx| quote::quote_selected(s, selected, tx),
        quote_selected_from: |s, selected, src, c, a, tx| quote::quote_selected_from(s, selected, src, c, a, tx),
        quote_selected_in: |s, msg| quote::selected_in(s, msg),
        quote_selection_changed: |s, change, tx| quote::selection_changed(s, change, tx),
        quote_send_result: |s, id, res| quote::send_result(s, id, res),
        quote_toolbar: quote::toolbar::<App>,
        quote_typed: |s, tx| quote::typed(s, tx),
    }
}

/// Shadowing `LineNotes<App>` adapter on split `wasm32` so `workspace_code` callers never coerce
/// the upstream `host::Notes` or pull `dyn LineCommentsHost` into the shared main module.
#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
pub struct Notes {
    inner: line_comments::host::Notes,
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl Notes {
    pub fn new(server: ServerKey, session: &str, surface: Surface) -> Rc<Self> {
        Rc::new(Self { inner: line_comments::host::Notes { server, session: session.to_owned(), surface } })
    }

    pub(super) fn from_spot(spot: &Spot) -> Self {
        Self {
            inner: line_comments::host::Notes {
                server: spot.server.clone(),
                session: spot.session.clone(),
                surface: spot.surface,
            },
        }
    }

    fn spot(&self, path: &str) -> Spot {
        Spot {
            server: self.inner.server.clone(),
            session: self.inner.session.clone(),
            surface: self.inner.surface,
            path: path.to_owned(),
        }
    }
}

#[cfg(all(target_arch = "wasm32", rune_wasm_split))]
impl LineNotes<App> for Notes {
    fn text_selection(&self, s: &mut App, viewer: &str, dragging: bool, selected: Option<(&str, Range, bool)>, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.text_selection)(self, s, viewer, dragging, selected, tx); return; }
        if !s.is_active_comment_server(&self.inner.server) { return; }
        let Some((path, range, backward)) = (!dragging).then_some(selected).flatten() else {
            pending::clear_pending_lc_selection(s); tx.live_only(); return;
        };
        pending::record_lc_selection(s, selection::Offer { viewer: viewer.to_owned(), spot: self.spot(path), range, backward }, tx);
    }

    fn version(&self, s: &App, path: &str) -> u64 {
        if let Some(m) = ready_module(s) { return (m.notes.version)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        let fver = if lc.by_server.is_empty() { 0 } else {
            lc.file_version_matching(&self.inner.server, &self.inner.session, self.inner.surface, path, crate::servers::runtime::same_peer_key)
        };
        let mut h = DefaultHasher::new();
        (s.kernel.slots.version(&ANNOTATIONS_SPLIT), fver, opencode_kernel::AppEnv::spellcheck(s)).hash(&mut h);
        h.finish()
    }

    fn commented(&self, s: &App, path: &str, side: Side, line: u32) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.commented)(self, s, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        !lc.by_server.is_empty()
            && lc.session_matching(&self.inner.server, &self.inner.session, crate::servers::runtime::same_peer_key)
                .is_some_and(|c| c.on_file(path).any(|it| it.selection.contains(line, Some(side))))
    }

    fn commented_lines(&self, s: &App, path: &str) -> Vec<(Side, u32)> {
        if let Some(m) = ready_module(s) { return (m.notes.commented_lines)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        Vec::new()
    }

    fn saved_comments_version(&self, s: &App, path: &str) -> u64 {
        if let Some(m) = ready_module(s) { return (m.notes.saved_version)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let _lc = s.kernel.slots.get(&LINE_COMMENTS);
        s.kernel.slots.version(&ANNOTATIONS_SPLIT)
    }

    fn annotations(&self, s: &App, p: &Pal, path: &str, side: Side, line: u32) -> Vec<El> {
        if let Some(m) = ready_module(s) { return (m.notes.annotations)(self, s, p, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        Vec::new()
    }

    fn has_annotations(&self, s: &App, p: &Pal, path: &str, side: Side, line: u32) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.has_annotations)(self, s, p, path, side, line); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        false
    }

    fn handoff(&self, s: &mut App, path: &str, h: Handoff, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.handoff)(self, s, path, h, tx); return; }
        if !s.is_active_comment_server(&self.inner.server) { return; }
        match h {
            Handoff::Selected(None) | Handoff::Ended(None) => pending::clear_pending_lc_handoff(s),
            Handoff::Selected(Some(_)) | Handoff::Ended(Some(_)) | Handoff::Unselected(_) => {
                pending::record_lc_handoff(s, self.spot(path), h, tx);
            }
        }
    }

    fn plus(&self, s: &mut App, path: &str, side: Option<Side>, line: u32, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.plus)(self, s, path, side, line, tx); return; }
        if !s.is_active_comment_server(&self.inner.server) { return; }
        tx.instant();
        lazy::request_open(s, lazy::OpenKind::LineCommentPlus { spot: Box::new(self.spot(path)), side, line }, Some(tx));
    }

    fn plus_quiet(&self, s: &App) -> bool { ready_module(s).is_some_and(|m| (m.notes.plus_quiet)(self, s)) }
    fn plus_quiet_on(&self, s: &App, path: &str) -> bool { ready_module(s).is_some_and(|m| (m.notes.plus_quiet_on)(self, s, path)) }

    fn pointer_moved(&self, s: &mut App, tx: &mut Tx) {
        if let Some(m) = ready_module(s) { (m.notes.pointer_moved)(self, s, tx); } else { tx.live_only(); }
    }

    fn pose_quiet(&self, s: &App, path: &str) -> bool {
        if let Some(m) = ready_module(s) { return (m.notes.pose_quiet)(self, s, path); }
        let _slot = s.kernel.slots.get(&ANNOTATIONS_SPLIT);
        let lc = s.kernel.slots.get(&LINE_COMMENTS);
        lc.by_server.is_empty() && matches!(lc.selection, selection::State::Idle) && !lazy::has_pending_lc_selection(s)
    }
}
